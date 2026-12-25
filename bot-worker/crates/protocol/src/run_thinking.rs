//! `src/client-protocol/run-thinking.ts`
use std::borrow::Borrow;

use tb_js::string::{tail16, trim};
use tb_js::{Value, json, obj};

use crate::run::{EntryKind, RunEntry, RunSummary, is_run_active, run_entry_schema};

/// An exact, bounded tail of an already-public foreground thought. Keep this
/// outside strict v1 run summaries so older clients still read the run normally.
/// Full thinking remains in the journal; no tool output or child text is used.
pub fn public_thinking_preview<E: Borrow<RunEntry>>(entries: &[E], run: &RunSummary) -> Option<Value> {
    if !is_run_active(run.phase) {
        return None;
    }
    entries.iter().rev().map(E::borrow).filter(|entry| entry.kind == EntryKind::Thinking && entry.scope.is_none()).find_map(|entry| {
        let full = trim(entry.text.as_deref().unwrap_or(""));
        if full.is_empty() || entry.revision > run.revision || !run_entry_schema().accepts(&json!(entry)) {
            return None;
        }
        let text = tail16(full, 600);
        Some(obj! {
            "version": 1, "runId": run.id, "revision": run.revision, "seq": entry.seq,
            "text": text, "truncated": full.len() > text.len(),
        })
    })
}
