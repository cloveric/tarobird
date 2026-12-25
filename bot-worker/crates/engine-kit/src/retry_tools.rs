//! `src/codex/retry-tools.ts`: learns how the commands of a failed Codex turn
//! ended before the turn is tried again.
use std::collections::HashSet;

use futures_util::future::LocalBoxFuture;
use tb_engine_api::errors::cancellation_unconfirmed;
use tb_js::abort::unless_aborted;
use tb_js::json::ValueExt;
use tb_js::{AbortSignal, Promise, Res, Value, abort};
use tokio::time::{Duration, Instant};

pub const CODEX_RETRY_TOOL_WAIT_MS: u64 = 30 * 60_000;
const ENDED: [&str; 3] = ["completed", "failed", "declined"];

/// What [`reconcile_codex_retry_commands`] needs to know and do.
pub struct RetryCommands<'a> {
    pub turn_id: &'a str,
    /// Commands the failed native turn actually started.
    pub owned_ids: &'a HashSet<String>,
    pub requested_ids: &'a [String],
    /// The turn's items as its last notification listed them.
    pub terminal_items: &'a Value,
    /// Asks Codex for items; resolves to its answer (`{ data: [{ turnId, item }] }`).
    pub read: &'a dyn Fn(Vec<String>, Option<AbortSignal>) -> Promise<Value>,
    /// Receives each command that ended.
    pub settled: &'a dyn Fn(Value) -> Promise<()>,
    /// Told once, with the commands still running.
    pub waiting: &'a dyn Fn(Vec<String>) -> Promise<()>,
    /// Whether the process that owns the commands is still there.
    pub is_available: Option<&'a dyn Fn() -> bool>,
    pub signal: Option<AbortSignal>,
}

/// The item's id when it is a command.
fn command_id(item: &Value) -> Option<&str> {
    let kind = item.str_prop("type")?;
    if kind != "commandExecution" && kind != "command_execution" {
        return None;
    }
    item.str_prop("id").filter(|id| !id.is_empty())
}

/// Commands still without a result, in the order they were asked for.
struct Remaining(Vec<String>);

impl Remaining {
    fn has(&self, id: &str) -> bool {
        self.0.iter().any(|known| known == id)
    }
}

/// Reads only the commands this failed native turn started. Neither a
/// foreground failure, an elapsed timeout nor a missing item proves that one
/// ended; the caller keeps its tool ledger until `settled` gets a real result.
pub async fn reconcile_codex_retry_commands(input: RetryCommands<'_>) -> Res {
    let requested: HashSet<&String> = input.requested_ids.iter().collect();
    let mut remaining = Remaining(Vec::new());
    for id in input.requested_ids {
        if input.owned_ids.contains(id) && !remaining.has(id) {
            remaining.0.push(id.clone());
        }
    }
    // Unknown, anonymous or oversized work stays fenced in the bridge. Do not
    // poll a part while another operation may need active intervention.
    if remaining.0.is_empty() || remaining.0.len() != requested.len() || remaining.0.len() > 100 {
        return Ok(());
    }
    let Err(error) = reconcile(&input, &mut remaining).await else { return Ok(()) };
    // Stop cancels the reconciliation, not the running native command. Do not
    // report it stopped, or replace the uncertainty with a timeout.
    match input.signal.as_ref().and_then(AbortSignal::reason) {
        Some(stop) if !remaining.0.is_empty() => {
            let reason = if stop.name() == "EngineRecoveryTimeoutError" { "runtime-deadline" } else { "tool-recovery" };
            Err(cancellation_unconfirmed(Some(error), Some(reason)))
        }
        _ => Err(error),
    }
}

/// Waits for an observer, but not beyond a stop.
fn notify(observer: Promise<()>, signal: Option<&AbortSignal>) -> LocalBoxFuture<'_, Res> {
    // A native item that ended is still unconfirmed to this caller until its
    // result is delivered; a cancelled observer must not use it up.
    Box::pin(unless_aborted(signal, observer))
}

async fn consume(input: &RetryCommands<'_>, remaining: &mut Remaining, items: &[Value]) -> Res {
    let signal = input.signal.as_ref();
    for item in items {
        abort::check(signal)?;
        let Some(id) = command_id(item).filter(|id| remaining.has(id)) else { continue };
        if !item.str_prop("status").is_some_and(|status| ENDED.contains(&status)) {
            continue;
        }
        notify((input.settled)(item.clone()), signal).await?;
        abort::check(signal)?;
        remaining.0.retain(|known| known != id);
    }
    Ok(())
}

async fn reconcile(input: &RetryCommands<'_>, remaining: &mut Remaining) -> Res {
    let signal = input.signal.as_ref();
    let gone = || input.is_available.is_some_and(|available| !available());
    abort::check(signal)?;
    consume(input, remaining, input.terminal_items.as_array().map_or(&[], Vec::as_slice)).await?;
    if remaining.0.is_empty() {
        return Ok(());
    }
    abort::check(signal)?;
    if gone() {
        return Ok(());
    }
    notify((input.waiting)(remaining.0.clone()), signal).await?;
    abort::check(signal)?;
    let deadline = Instant::now() + Duration::from_millis(CODEX_RETRY_TOOL_WAIT_MS);
    let (mut failures, mut polls) = (0, 0);
    while !remaining.0.is_empty() && Instant::now() < deadline {
        abort::check(signal)?;
        if gone() {
            return Ok(());
        }
        let read = (input.read)(remaining.0.clone(), input.signal.clone()).await;
        match read.and_then(|result| abort::check(signal).map(|()| result)) {
            Ok(result) => {
                failures = 0;
                // Reads of stored items may be empty while a known command
                // runs. Keep waiting for it; absence is neither success nor
                // failure. Foreign entries, other formats and unknown states
                // stay fenced.
                let Some(entries) = result.arr_prop("data") else { return Ok(()) };
                let known = |entry: &Value| {
                    let item = entry.get("item")?;
                    let status = item.str_prop("status")?;
                    let ours = entry.str_prop("turnId") == Some(input.turn_id) && remaining.has(command_id(item)?);
                    (ours && (status == "inProgress" || ENDED.contains(&status))).then(|| item.clone())
                };
                let Some(items) = entries.iter().map(known).collect::<Option<Vec<_>>>() else { return Ok(()) };
                consume(input, remaining, &items).await?;
            }
            Err(error) => {
                if signal.is_some_and(AbortSignal::is_aborted) {
                    return Err(error);
                }
                if gone() {
                    return Ok(());
                }
                // One failed read may recover; repeated failure keeps the fence.
                failures += 1;
                if failures >= 3 {
                    return Ok(());
                }
            }
        }
        let delay: u64 = [5000, 15_000, 30_000][polls.min(2)];
        polls += 1;
        if !remaining.0.is_empty() {
            let pause = async {
                tokio::time::sleep_until(deadline.min(Instant::now() + Duration::from_millis(delay))).await;
                Ok(())
            };
            match signal {
                Some(signal) => signal.race(pause).await?,
                None => pause.await?,
            }
        }
    }
    Ok(())
}
