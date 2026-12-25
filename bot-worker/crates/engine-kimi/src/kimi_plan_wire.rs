//! Plan snapshots of a background review, read from Kimi's session wire.
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::io::SeekFrom;
use std::rc::Rc;

use tb_engine_api::{PlanItem, PlanStatus};
use tb_js::json::{ValueExt, number_text};
use tb_js::promise::Chain;
use tb_js::{Map, Promise, Value, path, re};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

const CHUNK_BYTES: usize = 64 * 1024;
const MAX_RECORD_BYTES: usize = 4 * 1024 * 1024;
const CURSOR_CHECK_BYTES: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlanReadState {
    Pending,
    Ended,
    Unowned,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PlanRead {
    pub state: PlanReadState,
    pub snapshots: Vec<Vec<PlanItem>>,
}

struct Review {
    turn_id: String,
    task_id: String,
    ended: bool,
    failed: bool,
    snapshots: Vec<Vec<PlanItem>>,
}

#[derive(Default)]
struct WireCursor {
    dev: u64,
    ino: u64,
    modified_at: f64,
    offset: u64,
    boundary: Vec<u8>,
    record: Vec<u8>,
    skip_record: bool,
    latest_turn_id: Option<String>,
    owner_replaced: bool,
    active_review: Option<Rc<RefCell<Review>>>,
    reviews: HashMap<String, Rc<RefCell<Review>>>,
    owned_turns: HashSet<String>,
    tasks: HashSet<String>,
    /// `None`: conflicting call IDs cannot establish a parent.
    tool_turns: HashMap<String, Option<String>>,
}

/// One wire line as an object; anything else is not a record.
pub fn parse_kimi_wire_record(line: &str) -> Option<Map<String, Value>> {
    match tb_js::json::parse(line) {
        Ok(Value::Object(record)) => Some(record),
        _ => None,
    }
}

/// A prompt uses a numeric ID; a loop event carries the same ID as text.
pub(crate) fn turn_id(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::Number(number) => number.as_f64().map(number_text),
        Value::String(text) => Some(text.clone()),
        _ => None,
    }
}

fn plan_snapshot(value: Option<&Value>) -> Option<Vec<PlanItem>> {
    value?
        .as_array()?
        .iter()
        .map(|row| {
            let title = row.str_prop("title").filter(|title| !tb_js::string::trim(title).is_empty())?;
            let status = match row.str_prop("status")? {
                "done" => PlanStatus::Completed,
                "in_progress" => PlanStatus::InProgress,
                "pending" => PlanStatus::Pending,
                _ => return None,
            };
            Some(PlanItem { content: title.to_owned(), status })
        })
        .collect()
}

struct Reader {
    owner_turn_id: String,
    cursors: RefCell<HashMap<String, WireCursor>>,
}

/// Index one foreground owner's main wire as it grows. Keep only launch
/// evidence and committed snapshots; stream unrelated output in bounded chunks.
pub struct KimiContinuationPlanReader {
    reader: Rc<Reader>,
    tail: Chain,
}

impl KimiContinuationPlanReader {
    pub fn new(owner_turn_id: impl Into<String>) -> Self {
        Self { reader: Rc::new(Reader { owner_turn_id: owner_turn_id.into(), cursors: RefCell::default() }), tail: Chain::new() }
    }

    pub fn read(&self, wire_paths: &[String], review_turn_id: &str, task_id: &str, allow_open_review: bool) -> Promise<PlanRead> {
        let (reader, wire_paths) = (self.reader.clone(), wire_paths.to_vec());
        let (review_turn_id, task_id) = (review_turn_id.to_owned(), task_id.to_owned());
        // A periodic read may race the terminal read for the same review.
        self.tail.push(async move { Ok(reader.read(&wire_paths, &review_turn_id, &task_id, allow_open_review).await) })
    }
}

impl Reader {
    async fn read(&self, wire_paths: &[String], review_turn_id: &str, task_id: &str, allow_open_review: bool) -> PlanRead {
        let mut unowned = false;
        for wire_path in wire_paths {
            if path::basename(&path::dirname(wire_path)) != "main" {
                continue;
            }
            if !self.read_new_records(wire_path).await {
                continue;
            }
            let cursors = self.cursors.borrow();
            let Some(cursor) = cursors.get(wire_path) else { continue };
            let review = cursor.reviews.get(review_turn_id);
            if let Some(found) = review {
                let state = found.borrow();
                if state.task_id == task_id && !state.failed {
                    if state.ended {
                        return PlanRead { state: PlanReadState::Ended, snapshots: state.snapshots.clone() };
                    }
                    if cursor.active_review.as_ref().is_some_and(|active| Rc::ptr_eq(active, found)) {
                        let snapshots = if allow_open_review { state.snapshots.clone() } else { Vec::new() };
                        return PlanRead { state: PlanReadState::Pending, snapshots };
                    }
                }
            }
            unowned |= review.is_some() || cursor.owner_replaced || cursor.latest_turn_id.as_deref() == Some(review_turn_id);
        }
        PlanRead { state: if unowned { PlanReadState::Unowned } else { PlanReadState::Pending }, snapshots: Vec::new() }
    }

    /// Whether the cursor of this file is current.
    async fn read_new_records(&self, wire_path: &str) -> bool {
        // Reads run one after another, so the cursor can be taken out.
        let known = self.cursors.borrow_mut().remove(wire_path);
        match self.advance(wire_path, known).await {
            Ok((cursor, current)) => {
                if let Some(cursor) = cursor {
                    self.cursors.borrow_mut().insert(wire_path.to_owned(), cursor);
                }
                current
            }
            Err(_) => false,
        }
    }

    async fn advance(&self, wire_path: &str, known: Option<WireCursor>) -> std::io::Result<(Option<WireCursor>, bool)> {
        let file = tokio::fs::File::open(wire_path).await?.into_std().await;
        let (file, stats) = tokio::task::spawn_blocking(move || tb_js::fs::describe_file(&file).map(|stats| (file, stats))).await??;
        let mut handle = tokio::fs::File::from_std(file);
        if !stats.is_file {
            return Ok((known, false));
        }
        let mut cursor = known.filter(|cursor| cursor.dev == stats.dev && cursor.ino == stats.ino && stats.size >= cursor.offset);
        if let Some(same) = cursor.take_if(|cursor| cursor.offset == stats.size)
            && same.modified_at == stats.mtime_ms
        {
            return Ok((Some(same), true));
        }
        if let Some(known) = &cursor
            && !known.boundary.is_empty()
        {
            let mut boundary = vec![0; known.boundary.len()];
            handle.seek(SeekFrom::Start(known.offset - boundary.len() as u64)).await?;
            let matches = match handle.read_exact(&mut boundary).await {
                Ok(_) => boundary == known.boundary,
                Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => false,
                Err(error) => return Err(error),
            };
            if !matches {
                cursor = None;
            }
        }
        // A replacement, truncation, or changed seam invalidates cached ownership.
        let mut cursor = cursor.unwrap_or_else(|| WireCursor { dev: stats.dev, ino: stats.ino, ..WireCursor::default() });
        cursor.modified_at = stats.mtime_ms;
        handle.seek(SeekFrom::Start(cursor.offset)).await?;
        let mut buffer = vec![0; CHUNK_BYTES];
        while cursor.offset < stats.size {
            let wanted = CHUNK_BYTES.min(usize::try_from(stats.size - cursor.offset).unwrap_or(CHUNK_BYTES));
            let count = handle.read(&mut buffer[..wanted]).await?;
            if count == 0 {
                break;
            }
            let chunk = &buffer[..count];
            self.consume(&mut cursor, chunk);
            cursor.offset += count as u64;
            if chunk.len() >= CURSOR_CHECK_BYTES {
                cursor.boundary.clear();
            }
            cursor.boundary.extend_from_slice(&chunk[chunk.len().saturating_sub(CURSOR_CHECK_BYTES)..]);
            let excess = cursor.boundary.len().saturating_sub(CURSOR_CHECK_BYTES);
            cursor.boundary.drain(..excess);
        }
        Ok((Some(cursor), true))
    }

    fn consume(&self, cursor: &mut WireCursor, mut chunk: &[u8]) {
        while !chunk.is_empty() {
            let newline = chunk.iter().position(|byte| *byte == b'\n');
            let part = &chunk[..newline.unwrap_or(chunk.len())];
            if cursor.record.len() + part.len() > MAX_RECORD_BYTES {
                // A huge output record must not consume unbounded memory or hide the
                // following records. Discard through its next newline.
                cursor.skip_record = true;
                cursor.record = Vec::new();
            }
            let Some(newline) = newline else {
                if !cursor.skip_record {
                    cursor.record.extend_from_slice(part);
                }
                return;
            };
            if !cursor.skip_record {
                if cursor.record.is_empty() {
                    self.index_line(cursor, &String::from_utf8_lossy(part));
                } else {
                    let mut complete = std::mem::take(&mut cursor.record);
                    complete.extend_from_slice(part);
                    self.index_line(cursor, &String::from_utf8_lossy(&complete));
                }
            }
            cursor.skip_record = false;
            cursor.record.clear();
            chunk = &chunk[newline + 1..];
        }
    }

    fn index_line(&self, cursor: &mut WireCursor, line: &str) {
        if cursor.owned_turns.is_empty() && !line.contains("\"turn.prompt\"") {
            return;
        }
        if !re!(r#""(?:turn\.prompt|turn\.ended|task\.started|tool\.call|tools\.update_store)""#).test(line) {
            return;
        }
        let Some(record) = parse_kimi_wire_record(line).map(Value::Object) else { return };
        if record.str_prop("agentId") != Some("main") {
            return;
        }
        match record.str_prop("type") {
            Some("turn.prompt") => {
                cursor.active_review = None;
                let origin = record.prop("origin");
                let kind = origin.and_then(|origin| origin.str_prop("kind"));
                let id = turn_id(record.prop("turnId"));
                cursor.latest_turn_id.clone_from(&id);
                if kind == Some("user") {
                    let owner = &self.owner_turn_id;
                    cursor.owner_replaced |= cursor.owned_turns.contains(owner) && id.as_ref() != Some(owner);
                    // The native todo store is session-wide. No later review of an old
                    // task can inherit its previous user's ownership across this cut.
                    cursor.owned_turns.clear();
                    cursor.tasks.clear();
                    cursor.tool_turns.clear();
                    if !cursor.owner_replaced && id.as_ref() == Some(owner) {
                        cursor.owned_turns.insert(owner.clone());
                    }
                } else if kind == Some("task")
                    && let Some(id) = id.filter(|id| !id.is_empty())
                    && let Some(task_id) = origin.and_then(|origin| origin.str_prop("taskId"))
                    && cursor.tasks.contains(task_id)
                {
                    cursor.owned_turns.insert(id.clone());
                    let review =
                        Rc::new(RefCell::new(Review { turn_id: id.clone(), task_id: task_id.to_owned(), ended: false, failed: false, snapshots: Vec::new() }));
                    cursor.active_review = Some(review.clone());
                    cursor.reviews.insert(id, review);
                }
            }
            Some("turn.ended") => {
                let Some(active) = cursor.active_review.clone() else { return };
                let mut review = active.borrow_mut();
                if turn_id(record.prop("turnId")).as_ref() == Some(&review.turn_id) {
                    review.ended = true;
                    review.failed = record.str_prop("reason").is_some_and(|reason| reason != "completed");
                    cursor.active_review = None;
                }
            }
            Some("context.append_loop_event") => {
                if cursor.owned_turns.is_empty() {
                    return;
                }
                let Some(event) = record.prop("event") else { return };
                if event.str_prop("type") != Some("tool.call") {
                    return;
                }
                let Some(call_id) = event.str_prop("toolCallId") else { return };
                let Some(id) = turn_id(event.prop("turnId")).filter(|id| !id.is_empty()) else { return };
                match cursor.tool_turns.get_mut(call_id) {
                    None => {
                        cursor.tool_turns.insert(call_id.to_owned(), Some(id));
                    }
                    Some(known) if known.as_ref() != Some(&id) => *known = None,
                    Some(_) => {}
                }
            }
            Some("task.started") => {
                let Some(info) = record.prop("info") else { return };
                if info.str_prop("kind") != Some("process") || info.bool_prop("detached") != Some(true) {
                    return;
                }
                let (Some(task_id), Some(call_id)) = (info.str_prop("taskId"), info.str_prop("parentToolCallId")) else { return };
                // A detached start can reach the wire after its launching turn ends.
                if let Some(Some(parent)) = cursor.tool_turns.get(call_id)
                    && cursor.owned_turns.contains(parent)
                {
                    cursor.tasks.insert(task_id.to_owned());
                }
            }
            Some("tools.update_store") => {
                let Some(review) = &cursor.active_review else { return };
                if record.str_prop("key") != Some("todo") {
                    return;
                }
                if let Some(items) = plan_snapshot(record.prop("value")) {
                    review.borrow_mut().snapshots.push(items);
                }
            }
            _ => {}
        }
    }
}
