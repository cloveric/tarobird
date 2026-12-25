//! `src/codex/claude-session-usage.ts`
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tb_js::promise::Chain;
use tb_js::string::{len16, to_fixed};
use tb_js::{Res, Value, hash, json, path, schema, time, z};

use crate::file_mutex::{FileMutexOptions, with_file_mutex};
use crate::json_store::JsonStore;

const MAX_ENTRIES: usize = 512;
const MAX_RESULT_IDS: usize = 32;
const USAGE_IO_TIMEOUT_MS: u64 = 2_000;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    key: String,
    /// High-water mark of the session's cumulative ledger already accounted for.
    total_cost_usd: f64,
    /// Recent result ids, so a late or repeated frame is never counted again.
    result_ids: Vec<String>,
    updated_at: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct State {
    version: u8,
    entries: Vec<Entry>,
}

impl State {
    const EMPTY: Self = Self { version: 1, entries: Vec::new() };
}

schema! {
    fn entry_schema() = z::object([
        ("key", z::string().regex("^[a-f0-9]{64}$", "")),
        ("totalCostUsd", z::number().nonnegative()),
        ("resultIds", z::array(z::string().max(128)).max(MAX_RESULT_IDS as f64).default(Value::Array(Vec::new()))),
        ("updatedAt", z::number()),
    ]);
    fn state_schema() = z::object([("version", z::literal(1)), ("entries", z::array(entry_schema()).max(MAX_ENTRIES as f64))]);
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClaudeResultCost {
    /// This result's own cost; `None` whenever it cannot be proven exactly once.
    pub cost_usd: Option<f64>,
    /// A baseline for this session is durably stored (or in memory without a file).
    pub baseline_saved: bool,
}

impl ClaudeResultCost {
    const UNKNOWN: Self = Self { cost_usd: None, baseline_saved: false };
}

/// Pure accounting step. The stored total only rises: a lower total is a late
/// frame or a ledger reset, so it is unknown and cannot reopen an already counted
/// interval. A session without a baseline is unknown unless the CLI created it in
/// this worker (`fresh`), whose ledger starts at zero.
///
/// Changes `state` and says whether it did.
fn apply_result(state: &mut State, key: &str, total: f64, result_id: Option<&str>, fresh: bool) -> (Option<f64>, bool) {
    let position = state.entries.iter().position(|entry| entry.key == key);
    if let (Some(index), Some(id)) = (position, result_id)
        && state.entries[index].result_ids.iter().any(|known| known == id)
    {
        return (Some(0.0), false);
    }
    let existing = position.map(|index| state.entries.remove(index));
    let previous = existing.as_ref().map(|entry| entry.total_cost_usd).or(fresh.then_some(0.0));
    let lower = previous.filter(|previous| total < *previous);
    let mut result_ids = existing.map(|entry| entry.result_ids).unwrap_or_default();
    if let Some(id) = result_id {
        result_ids.push(id.to_owned());
        let extra = result_ids.len().saturating_sub(MAX_RESULT_IDS);
        result_ids.drain(..extra);
    }
    state.entries.push(Entry { key: key.to_owned(), total_cost_usd: lower.unwrap_or(total), result_ids, updated_at: time::now_ms() as f64 });
    let extra = state.entries.len().saturating_sub(MAX_ENTRIES);
    state.entries.drain(..extra);
    let cost = previous.filter(|_| lower.is_none()).and_then(|previous| to_fixed(total - previous, 12).parse().ok());
    (cost, true)
}

pub struct RecordResult<'a> {
    pub session_id: &'a str,
    pub workspace: Option<&'a str>,
    pub total_cost_usd: Option<&'a Value>,
    pub result_id: Option<&'a str>,
    pub fresh_ledger: bool,
}

struct Inner {
    file: Option<(String, JsonStore<State>)>,
    io_timeout_ms: u64,
    memory: RefCell<State>,
    queue: Chain,
    warned: Cell<bool>,
}

/// Claude Code reports `total_cost_usd` as the session's cumulative ledger, and
/// `-r` restores that ledger in a new process (verified with Claude Code 2.1.307);
/// `usage` is per turn. OpenCode reports its session cost the same way. Converts each foreground result into its own cost using a
/// per native session and workspace baseline. Stores only hashed keys, totals,
/// result ids and timestamps.
///
/// With a file, every result is a mutex-guarded transaction that re-reads the
/// baselines and durably writes the new one before its cost is released, so
/// concurrent adapters or processes on the same ledger cannot lose each other's
/// baselines, and a crash can only drop a cost, never count it twice. A failed or
/// slow write releases no cost and leaves the old baseline, which charges that
/// interval once with the next recorded result.
#[derive(Clone)]
pub struct ClaudeSessionUsage(Rc<Inner>);

impl ClaudeSessionUsage {
    pub fn new(file: Option<&str>) -> Self {
        Self::with_timeout(file, USAGE_IO_TIMEOUT_MS)
    }

    pub fn with_timeout(file: Option<&str>, io_timeout_ms: u64) -> Self {
        let file = file.filter(|file| !file.is_empty()).map(|file| {
            let store = JsonStore::new(file, |value| {
                let value = state_schema().parse(&value)?;
                Ok(serde_json::from_value(value)?)
            });
            (file.to_owned(), store)
        });
        Self(Rc::new(Inner { file, io_timeout_ms, memory: RefCell::new(State::EMPTY), queue: Chain::new(), warned: Cell::new(false) }))
    }

    pub async fn record_result(&self, input: RecordResult<'_>) -> ClaudeResultCost {
        let Some(total) = input.total_cost_usd.and_then(Value::as_f64).filter(|total| total.is_finite() && *total >= 0.0) else {
            return ClaudeResultCost::UNKNOWN;
        };
        let workspace = input.workspace.filter(|workspace| !workspace.is_empty()).map(|workspace| path::resolve(&[workspace])).unwrap_or_default();
        let key = hash::sha256_hex(json::stringify(&[input.session_id, &workspace]));
        let result_id = input.result_id.filter(|id| !id.is_empty() && len16(id) <= 128).map(str::to_owned);
        let fresh = input.fresh_ledger;
        let Some((file, store)) = self.0.file.clone() else {
            let (cost_usd, _) = apply_result(&mut self.0.memory.borrow_mut(), &key, total, result_id.as_deref(), fresh);
            return ClaudeResultCost { cost_usd, baseline_saved: true };
        };
        let abandoned = Rc::new(Cell::new(false));
        let (inner, given_up) = (self.0.clone(), abandoned.clone());
        // Keep one transaction at a time even after a caller times out.
        let transaction = self.0.queue.push(async move {
            let options = FileMutexOptions { wait_timeout_ms: Some(inner.io_timeout_ms as f64), ..FileMutexOptions::default() };
            let task = move || async move {
                if given_up.get() {
                    return Ok(ClaudeResultCost::UNKNOWN);
                }
                let mut state = inner.read_durable(&store).await?;
                let (cost_usd, changed) = apply_result(&mut state, &key, total, result_id.as_deref(), fresh);
                // A caller that already gave up must not move the baseline past a cost it never released.
                if given_up.get() {
                    return Ok(ClaudeResultCost::UNKNOWN);
                }
                if changed {
                    store.write(&state).await?;
                }
                Ok(ClaudeResultCost { cost_usd, baseline_saved: true })
            };
            with_file_mutex(&file, task, options).await
        });
        match tokio::time::timeout(Duration::from_millis(self.0.io_timeout_ms), transaction).await {
            Ok(Ok(cost)) => cost,
            _ => {
                abandoned.set(true);
                self.0.warn("Session usage baselines could not be saved; affected costs are reported as unknown.");
                ClaudeResultCost::UNKNOWN
            }
        }
    }

    pub async fn flush(&self) {
        self.0.queue.idle().await;
    }
}

impl Inner {
    fn warn(&self, message: &str) {
        if !self.warned.replace(true) {
            tb_js::warn!("{message}");
        }
    }

    /// Re-read inside the transaction. A corrupt cache is set aside (its sessions
    /// become unknown); any other read failure aborts without overwriting the file.
    async fn read_durable(&self, store: &JsonStore<State>) -> Res<State> {
        match store.read(State::EMPTY).await {
            Err(error) if error.is("SyntaxError") || error.is("ZodError") => {
                store.quarantine_current_file("corrupt").await?;
                self.warn("Session usage baselines were unreadable and have been set aside; affected costs are reported as unknown.");
                Ok(State::EMPTY)
            }
            result => result,
        }
    }
}
