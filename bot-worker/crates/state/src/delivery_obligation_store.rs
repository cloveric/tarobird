//! Durable delivery-obligation ledger (adapted from Hermes's delivery_ledger).
//!
//! A final engine response that was generated but not yet confirmed-delivered
//! is the one artifact the bridge can lose without a trace: the turn already
//! burned its tokens, the text exists only in memory, and a crash between
//! "engine finished" and "platform ACK" drops it silently. This store records a
//! small durable row per outbound final response with checkpoints around the
//! send (pending → attempting → delivered/failed), and on the next boot
//! `sweep_recoverable_deliveries` claims rows whose owning process is dead so
//! the service can redeliver them.
//!
//! Crash semantics are explicit about ambiguity:
//! - pending    — the send never started: redeliver plainly, no dup risk.
//! - attempting — crashed mid-send: the platform MAY already have the message.
//!   Redelivered WITH a visible recovered-reply marker, so the contract is
//!   honest at-least-once, never a silent duplicate.
//! - failed     — rejected once; the restart is a retry boundary when the
//!   persisted response still passes delivery preflight. Also carries the
//!   marker.
//! - delivered  — nothing to do; retention prunes.
//!
//! Poison rows cannot spin: attempts are capped, stale rows expire, and both
//! transition to "abandoned". Everything here is best-effort by design: a
//! ledger failure must never prevent an actual send, so the bookkeeping
//! functions swallow their own errors.
use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::HashSet;
use std::rc::Rc;

use tb_js::hash::sha256_hex;
use tb_js::json::ValueExt;
use tb_js::string::{head16, trim};
use tb_js::{Map, Res, Value, bail, json, obj};

use crate::delivery_body_store::{DeliveryBodyRef, prune_delivery_bodies, read_delivery_body, write_delivery_body};
use crate::file_mutex::{FileMutexOptions, with_file_mutex};
use crate::files::{self, join};
use crate::json_store::JsonStore;
use crate::os;

pub const DELIVERY_MAX_ATTEMPTS: u32 = 3;
pub const DELIVERY_STALE_AFTER_MS: i64 = 24 * 60 * 60_000;
const RETENTION_MS: i64 = 7 * 24 * 60 * 60_000;
const MAX_ROWS: usize = 200;
/// Existing platform behavior keeps this inline limit. Gateway opts into a
/// separate durable body for longer replies so the small index does not balloon.
const MAX_CONTENT_BYTES: usize = 200_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeliveryChannel {
    Lark,
    Telegram,
}

impl DeliveryChannel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Lark => "lark",
            Self::Telegram => "telegram",
        }
    }
}

/// One row as it is stored. Rows are changed in place, so whatever another
/// version put into them stays there.
#[derive(Clone, Debug, PartialEq)]
pub struct DeliveryObligationRecord(Map<String, Value>);

impl DeliveryObligationRecord {
    fn parse(row: &Value) -> Option<Self> {
        let texts = ["id", "chatId", "content", "state"].iter().all(|key| row.str_prop(key).is_some());
        (texts && row.f64_prop("createdAt").is_some()).then(|| row.as_object().cloned().map(Self))?
    }
    fn text(&self, key: &str) -> &str {
        self.0.get(key).and_then(Value::as_str).unwrap_or_default()
    }
    fn optional(&self, key: &str) -> Option<&str> {
        self.0.get(key).and_then(Value::as_str)
    }
    /// The number JavaScript would calculate with.
    fn number(&self, key: &str) -> f64 {
        match self.0.get(key) {
            Some(Value::Null) => 0.0,
            Some(value) => value.as_f64().unwrap_or(f64::NAN),
            None => f64::NAN,
        }
    }
    fn set(&mut self, key: &str, value: impl Into<Value>) {
        self.0.insert(key.to_owned(), value.into());
    }

    pub fn id(&self) -> &str {
        self.text("id")
    }
    /// "lark" or "telegram".
    pub fn channel(&self) -> &str {
        self.text("channel")
    }
    pub fn chat_id(&self) -> &str {
        self.text("chatId")
    }
    pub fn conversation_key(&self) -> Option<&str> {
        self.optional("conversationKey")
    }
    pub fn reply_to(&self) -> Option<&str> {
        self.optional("replyTo")
    }
    pub fn reply_in_thread(&self) -> Option<bool> {
        self.0.get("replyInThread").and_then(Value::as_bool)
    }
    /// Empty when the text is stored outside; use `read_delivery_obligation_content`.
    pub fn content(&self) -> &str {
        self.text("content")
    }
    pub fn content_ref(&self) -> Option<&Value> {
        self.0.get("contentRef")
    }
    /// pending, attempting, delivered, failed or abandoned.
    pub fn state(&self) -> &str {
        self.text("state")
    }
    pub fn attempts(&self) -> f64 {
        self.number("attempts")
    }
    pub fn created_at(&self) -> f64 {
        self.number("createdAt")
    }
    pub fn updated_at(&self) -> f64 {
        self.number("updatedAt")
    }
    pub fn owner_pid(&self) -> f64 {
        self.number("ownerPid")
    }
    pub fn last_error(&self) -> Option<&str> {
        self.optional("lastError")
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct RecoverableDelivery {
    pub row: DeliveryObligationRecord,
    /// True when the platform may already have this message (crashed mid-send
    /// or a definitive rejection); redeliver with a visible marker.
    pub needs_marker: bool,
}

fn is_process_alive(pid: f64) -> bool {
    if pid.fract() != 0.0 || pid <= 0.0 || pid.is_nan() {
        return false;
    }
    match os::probe(pid as i64) {
        Ok(()) => true,
        Err(error) => error.has_code("EPERM"),
    }
}

pub fn resolve_delivery_obligations_path(state_dir: &str) -> String {
    join(state_dir, "delivery-obligations.json")
}

pub fn compute_obligation_id(conversation_key: &str, message_ref: &str, content: &str) -> String {
    sha256_hex(format!("{conversation_key}|{message_ref}|{content}"))[..24].to_owned()
}

async fn load_rows(file_path: &str) -> Res<Vec<DeliveryObligationRecord>> {
    let raw = match files::read_text(file_path).await {
        Ok(raw) => raw,
        // Never turn corruption or inaccessible data into an empty replacement.
        Err(error) if error.has_code("ENOENT") => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let parsed = tb_js::json::parse(&raw)?;
    let Some(rows) = parsed.arr_prop("obligations") else { bail!("delivery_ledger_invalid") };
    let valid: Option<Vec<_>> = rows.iter().map(DeliveryObligationRecord::parse).collect();
    match valid {
        Some(valid) => Ok(valid),
        None => bail!("delivery_ledger_invalid_row"),
    }
}

async fn save_rows(file_path: &str, rows: &[DeliveryObligationRecord]) -> Res {
    let rows: Vec<Value> = rows.iter().map(|row| Value::Object(row.0.clone())).collect();
    JsonStore::untyped(file_path).write(&json!({ "obligations": rows })).await
}

fn prune(mut rows: Vec<DeliveryObligationRecord>, now: i64) -> Vec<DeliveryObligationRecord> {
    let cutoff = (now - RETENTION_MS) as f64;
    // The history budget can trim only settled deliveries. Pending retries stay
    // claimable until recovery settles them through its normal rules.
    let rank = |row: &DeliveryObligationRecord| match row.state() {
        "delivered" => 0,
        "abandoned" => 1,
        _ => 2,
    };
    rows.retain(|row| rank(row) == 2 || !matches!(row.updated_at().partial_cmp(&cutoff), Some(Ordering::Less)));
    if rows.len() > MAX_ROWS {
        let active = rows.iter().filter(|row| rank(row) == 2).count();
        // A damaged row counts as the oldest: an order must be total here.
        let at = |row: &DeliveryObligationRecord| if row.updated_at().is_nan() { f64::NEG_INFINITY } else { row.updated_at() };
        rows.sort_by(|a, b| rank(b).cmp(&rank(a)).then_with(|| at(b).total_cmp(&at(a))));
        rows.truncate(MAX_ROWS.max(active));
    }
    rows
}

async fn mutate<Fut>(state_dir: &str, change: impl FnOnce(Vec<DeliveryObligationRecord>, i64) -> Fut + 'static) -> Res
where
    Fut: Future<Output = Res<Vec<DeliveryObligationRecord>>>,
{
    let file_path = resolve_delivery_obligations_path(state_dir);
    let state_dir = state_dir.to_owned();
    let task = {
        let file_path = file_path.clone();
        move || async move {
            let now = tb_js::time::now_ms();
            let rows = load_rows(&file_path).await?;
            let kept = prune(change(rows, now).await?, now);
            save_rows(&file_path, &kept).await?;
            // Serialized with body creation and the index commit. Referenced
            // bodies, including settled rows within retention, are never removed.
            let references: HashSet<String> = kept.iter().filter_map(|row| DeliveryBodyRef::parse(row.content_ref())).map(|body| body.sha256).collect();
            prune_delivery_bodies(&state_dir, &references, (now - RETENTION_MS) as f64).await;
            Ok(())
        }
    };
    with_file_mutex(&format!("{file_path}.mutex"), task, FileMutexOptions::default()).await
}

#[derive(Clone, Debug)]
pub struct DeliveryObligationInput {
    pub channel: DeliveryChannel,
    pub chat_id: String,
    pub conversation_key: Option<String>,
    pub reply_to: Option<String>,
    pub reply_in_thread: Option<bool>,
    pub content: String,
    /// Only the authenticated Gateway surface can opt into out-of-line bodies.
    pub allow_large_content: bool,
}

/// Record a final response as owed to the platform (state "pending"). Returns
/// the obligation id, or `None` when the ledger declined (oversize content) or
/// failed; the caller must treat that as "no ledger this turn".
pub async fn record_delivery_obligation(state_dir: &str, input: DeliveryObligationInput) -> Option<String> {
    let large = input.content.len() > MAX_CONTENT_BYTES;
    let gateway = input.allow_large_content && input.channel == DeliveryChannel::Lark && input.chat_id.starts_with("gw_");
    if trim(&input.content).is_empty() || (large && !gateway) {
        return None;
    }
    let id = compute_obligation_id(input.conversation_key.as_deref().unwrap_or(&input.chat_id), input.reply_to.as_deref().unwrap_or_default(), &input.content);
    let (directory, row_id) = (state_dir.to_owned(), id.clone());
    let recorded = mutate(state_dir, move |mut rows, now| async move {
        let content_ref = if large { Some(write_delivery_body(&directory, &input.content).await?) } else { None };
        let filled = |text: Option<String>| text.filter(|text| !text.is_empty());
        let record = obj! {
            "id": row_id,
            "channel": input.channel.as_str(),
            "chatId": input.chat_id,
            "conversationKey" ?: filled(input.conversation_key),
            "replyTo" ?: filled(input.reply_to),
            "replyInThread" ?: input.reply_in_thread,
            "content": if large { "" } else { input.content.as_str() },
            "contentRef" ?: content_ref,
            "state": "pending",
            "attempts": 0,
            "createdAt": now,
            "updatedAt": now,
            "ownerPid": os::pid(),
        };
        rows.retain(|row| row.id() != row_id);
        rows.extend(DeliveryObligationRecord::parse(&record));
        Ok(rows)
    });
    recorded.await.ok().map(|()| id)
}

/// Best-effort: ledger bookkeeping must never surface into the send path.
async fn update_state(state_dir: &str, id: &str, state: &'static str, error: Option<&str>) {
    let id = id.to_owned();
    let error = error.filter(|error| !error.is_empty()).map(|error| head16(error, 500).to_owned());
    let _ = mutate(state_dir, move |mut rows, now| async move {
        for row in rows.iter_mut().filter(|row| row.id() == id) {
            row.set("state", state);
            row.set("updatedAt", now);
            if let Some(error) = &error {
                row.set("lastError", error.as_str());
            }
        }
        Ok(rows)
    })
    .await;
}

pub async fn mark_delivery_attempting(state_dir: &str, id: &str) {
    update_state(state_dir, id, "attempting", None).await;
}

pub async fn mark_delivery_delivered(state_dir: &str, id: &str) {
    update_state(state_dir, id, "delivered", None).await;
}

pub async fn mark_delivery_failed(state_dir: &str, id: &str, error: Option<&str>) {
    update_state(state_dir, id, "failed", error).await;
}

/// Settle a delivery that cannot become valid through a restart retry.
pub async fn mark_delivery_abandoned(state_dir: &str, id: &str, error: Option<&str>) {
    update_state(state_dir, id, "abandoned", error).await;
}

pub type DeliveryFilter = Rc<dyn Fn(&DeliveryObligationRecord) -> bool>;

#[derive(Clone, Default)]
pub struct SweepOptions {
    pub now: Option<i64>,
    pub channel: Option<DeliveryChannel>,
    /// Shared Lark/Gateway ledgers must select their destination BEFORE
    /// claiming, expiring, or incrementing attempts on another surface's row.
    pub matches: Option<DeliveryFilter>,
}

/// Claim undelivered rows owned by dead processes and return them for
/// redelivery. Claiming re-stamps the owner to THIS process and increments
/// attempts. Rows over the attempts cap or older than the stale cutoff
/// transition to "abandoned" instead of being returned (a poison reply must not
/// spin forever, and a day-old reply must not suddenly reappear).
pub async fn sweep_recoverable_deliveries(state_dir: &str, options: SweepOptions) -> Vec<RecoverableDelivery> {
    let claimed = Rc::new(RefCell::new(Vec::new()));
    let found = claimed.clone();
    let swept = mutate(state_dir, move |mut rows, default_now| async move {
        let now = options.now.unwrap_or(default_now);
        let me = os::pid() as f64;
        for row in &mut rows {
            if !matches!(row.state(), "pending" | "attempting" | "failed")
                || options.channel.is_some_and(|channel| row.channel() != channel.as_str())
                || options.matches.as_ref().is_some_and(|matches| !matches(row))
            {
                continue;
            }
            let owner = row.owner_pid();
            if owner != me && is_process_alive(owner) {
                continue; // a live service still owns this row
            }
            if owner == me && row.updated_at() >= (now - 1_000) as f64 {
                continue; // freshly written by this very process; not a recovery case
            }
            if row.attempts() >= f64::from(DELIVERY_MAX_ATTEMPTS) || now as f64 - row.created_at() > DELIVERY_STALE_AFTER_MS as f64 {
                row.set("state", "abandoned");
                row.set("updatedAt", now);
                continue;
            }
            row.set("attempts", row.attempts() + 1.0);
            row.set("updatedAt", now);
            row.set("ownerPid", os::pid());
            found.borrow_mut().push(RecoverableDelivery { row: row.clone(), needs_marker: row.state() != "pending" });
        }
        Ok(rows)
    });
    match swept.await {
        Ok(()) => claimed.take(),
        Err(_) => Vec::new(),
    }
}

/// Read-only index dump. Large Gateway bodies are resolved separately through
/// `read_delivery_obligation_content`, not loaded by every inspection or
/// mutation.
pub async fn read_delivery_obligations(state_dir: &str) -> Vec<DeliveryObligationRecord> {
    load_rows(&resolve_delivery_obligations_path(state_dir)).await.unwrap_or_default()
}

/// Resolve one claimed body at a time; never materialize every large reply on
/// an ordinary ledger update or sweep. Bad or missing bodies must fail recovery.
pub async fn read_delivery_obligation_content(state_dir: &str, row: &DeliveryObligationRecord) -> Res<String> {
    if row.content_ref().is_none() {
        return Ok(row.content().to_owned());
    }
    if row.channel() != "lark" || !row.chat_id().starts_with("gw_") {
        bail!("delivery_body_destination_invalid");
    }
    read_delivery_body(state_dir, row.content_ref()).await
}

/// Config gate (default ON). `CCTB_DELIVERY_LEDGER=off|0|false|no` disables.
pub fn delivery_ledger_enabled() -> bool {
    enabled_by(std::env::var("CCTB_DELIVERY_LEDGER").ok().as_deref())
}

fn enabled_by(value: Option<&str>) -> bool {
    !matches!(trim(value.unwrap_or_default()).to_lowercase().as_str(), "off" | "0" | "false" | "no")
}

#[cfg(test)]
#[path = "delivery_tests.rs"]
mod tests;
