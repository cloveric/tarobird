//! Child agents of a turn: who still works, and what that means for a retry.
use std::cell::Cell;
use std::rc::Rc;

use tb_engine_api::{EngineStreamEvent, ToolProgress, ToolResult};
use tb_engine_kit::subagent_activity::codex_subagent_activity;
use tb_engine_kit::turn_retry::{EngineRetryReceipt, RetryMode, engine_retry_reason, engine_retryable_error};
use tb_js::json::ValueExt;
use tb_js::timer::set_timeout;
use tb_js::{AbortSignal, JsError, Promise, Res, Value, abort, bail, json};
use tb_locale::{Arg, host_t};
use tb_state::logical_session::is_logical_session_id;

use super::errors::{codex_transient_retry_reason, turn_status};
use super::items::{extract_codex_tool_item, progress};
use super::rpc::RequestOptions;
use super::turn::{ChildTurn, ChildWork, PendingTurn, SharedLedger, is_terminal_child_state, only_observes_children};
use super::{CodexAppServerAdapter, readers};
use tb_engine_kit::retry_tools::{RetryCommands, reconcile_codex_retry_commands};
use tb_js::object_order::entries as js_entries;

const RECENT_CHILD_TURNS_MAX: usize = 128;
/// Standalone adapter callers may not run the bridge recovery loop.
const RETRY_LEASE_MS: u64 = 60_000;
const RETRY_READ_TIMEOUT_MS: u64 = 5_000;

/// `(kind, native id, agent)` of a lifecycle receipt.
fn activity_parts(activity: &EngineStreamEvent) -> Option<(&str, &str, &str)> {
    match activity {
        EngineStreamEvent::SubagentActivity { id, kind, agent_id, .. } => Some((kind, id, agent_id)),
        _ => None,
    }
}

/// Releases a retry lease however the reconciliation ends.
struct LeaseGuard(CodexAppServerAdapter, u64);

impl Drop for LeaseGuard {
    fn drop(&mut self) {
        self.0.release_retry_tools(self.1);
    }
}

impl CodexAppServerAdapter {
    pub(super) fn next_child_work_seq(&self) -> u64 {
        let seq = self.child_work_seq.get() + 1;
        self.child_work_seq.set(seq);
        seq
    }

    fn release_retry_tools(&self, lease: u64) {
        let released = self.retry_tool_leases.borrow_mut().remove(&lease);
        if released.is_some() {
            drop(released);
            self.notify_idle_waiters_if_idle();
        }
    }

    /// `turn/completed status=failed` for this exact pending turn is Codex's
    /// authoritative foreground terminal. The admitted user input and any completed
    /// items remain in the native thread, so recovery continues that thread and never
    /// replays the original request. Structured `codexErrorInfo` decides the reason;
    /// the provider message (never appended stderr) is only consulted when an older
    /// Codex sends no structured code. Side (ephemeral) turns are never resumed.
    pub(super) fn with_completed_turn_retry_receipt(
        &self,
        failure: JsError,
        pending: &Rc<PendingTurn>,
        turn: Option<&Value>,
        provider_message: &str,
        error_info: Option<&Value>,
    ) -> JsError {
        if turn_status(turn) != Some("failed") || pending.ephemeral || is_logical_session_id(&pending.thread_id) {
            return failure;
        }
        // The terminal turn's item summary can carry collab calls whose item
        // notifications were never seen; account for them before deciding.
        let items = turn.and_then(|turn| turn.prop("items"));
        for item in items.and_then(Value::as_array).into_iter().flatten() {
            self.track_child_work(Some(pending), Some(item), false, true);
        }
        let reason = match error_info {
            Some(info) => codex_transient_retry_reason(info),
            None => engine_retry_reason(provider_message),
        };
        let Some(reason) = reason else { return failure };
        let owned_ids = pending.unfinished_command_ids.borrow().clone();
        let mut receipt = EngineRetryReceipt {
            session_id: pending.thread_id.clone(),
            mode: RetryMode::Continue,
            reason,
            // A child agent this turn started or continued may still be running. The
            // host keeps this context and usage but must not continue alongside it.
            unfinished_work: pending.child_work.borrow().has_live_work(),
            reconcile_tools: None,
            release_tools: None,
            retry_after_ms: None,
            usage: pending.usage.borrow().clone(),
        };
        if let Some(turn_id) = pending.turn_id().filter(|_| !owned_ids.is_empty()) {
            let lease = self.next_lease.get();
            self.next_lease.set(lease + 1);
            let this = self.clone();
            let timer = set_timeout(RETRY_LEASE_MS, move || this.release_retry_tools(lease));
            self.retry_tool_leases.borrow_mut().insert(lease, Some(timer));
            let this = self.clone();
            receipt.release_tools = Some(Rc::new(move || this.release_retry_tools(lease)));
            let (this, pending, terminal_items) = (self.clone(), pending.clone(), items.cloned());
            let generation = self.child_generation.get();
            let claimed = Cell::new(false);
            receipt.reconcile_tools = Some(Rc::new(move |requested_ids, signal, locale| {
                if claimed.get() || !this.retry_tool_leases.borrow().contains_key(&lease) {
                    return Promise::resolved(());
                }
                claimed.set(true);
                // The lease stays, without its deadline.
                let timer = this.retry_tool_leases.borrow_mut().insert(lease, None);
                drop(timer);
                let guard = LeaseGuard(this.clone(), lease);
                let locale = locale.unwrap_or(tb_engine_api::Locale::En);
                let (this, pending, turn_id) = (this.clone(), pending.clone(), turn_id.clone());
                let (owned_ids, terminal_items) = (owned_ids.clone(), terminal_items.clone());
                Promise::start(async move {
                    let _released = guard;
                    reconcile_codex_retry_commands(RetryCommands {
                        turn_id: &turn_id,
                        owned_ids: &owned_ids,
                        requested_ids: &requested_ids,
                        terminal_items: terminal_items.as_ref().unwrap_or(&Value::Null),
                        read: &|item_ids, signal| Promise::start(this.clone().read_commands(pending.clone(), turn_id.clone(), generation, item_ids, signal)),
                        settled: &|item| Promise::start(report_settled_command(pending.clone(), item, locale)),
                        waiting: &|ids| Promise::start(report_waiting_commands(pending.clone(), ids, locale)),
                        is_available: Some(&|| generation == this.child_generation.get() && this.has_child()),
                        signal,
                    })
                    .await
                })
            }));
        }
        let message = failure.message().to_owned();
        engine_retryable_error(message, receipt, Some(failure))
    }

    async fn read_commands(self, pending: Rc<PendingTurn>, turn_id: String, generation: u64, item_ids: Vec<String>, signal: Option<AbortSignal>) -> Res<Value> {
        abort::check(signal.as_ref())?;
        if generation != self.child_generation.get() {
            bail!("Native command owner changed during recovery");
        }
        let params = json!({ "threadId": pending.thread_id, "turnId": turn_id, "itemIds": item_ids });
        self.request("thread/items/read", params, RequestOptions::within(RETRY_READ_TIMEOUT_MS).signal(signal)).await
    }

    /// Records collab calls of the exact foreground turn. A completed launch call
    /// only means the request was delivered (its agentsStates usually say
    /// pendingInit), never that the child finished.
    pub(super) fn track_child_work(&self, pending: Option<&Rc<PendingTurn>>, call: Option<&Value>, started: bool, from_terminal_summary: bool) {
        let (Some(pending), Some(call)) = (pending, call) else { return };
        if call.str_prop("type") != Some("collabAgentToolCall") {
            return;
        }
        let mut ledger = pending.child_work.borrow_mut();
        let ledger = &mut *ledger;
        let id = readers::text(Some(call), "id");
        if let Some(id) = id {
            let is_new = ledger.seen_items.insert(id.to_owned());
            if from_terminal_summary && !is_new {
                return;
            }
        }
        let seq = self.next_child_work_seq();
        if call.str_prop("tool").is_none_or(|tool| !only_observes_children(tool)) {
            let receivers: Vec<&str> =
                call.arr_prop("receiverThreadIds").into_iter().flatten().filter_map(Value::as_str).filter(|receiver| !receiver.is_empty()).collect();
            match (started, id) {
                (true, Some(id)) => {
                    ledger.launches_in_flight.insert(id.to_owned());
                    ledger.launch_starts.insert(id.to_owned(), seq);
                }
                (true, None) => ledger.unattributed = true,
                (false, id) => {
                    if let Some(id) = id {
                        ledger.launches_in_flight.remove(id);
                    }
                    // Without a receiver the child cannot be followed; a failed call with
                    // no receiver started nothing.
                    if receivers.is_empty() && call.str_prop("status") != Some("failed") {
                        ledger.unattributed = true;
                    }
                }
            }
            // Evidence counts from the moment this launch began, even if the child's
            // turn starts before the call reports completion.
            let launch_seq = id.and_then(|id| ledger.launch_starts.get(id).copied()).unwrap_or(seq);
            for receiver in receivers {
                if ledger.children.get(receiver).is_some_and(|known| known.launch_seq >= launch_seq) {
                    continue;
                }
                let mut child = ChildWork { launch_seq, live: true, started: None };
                if let Some(ChildTurn { started: Some((turn_id, started_seq)), completed }) = self.recent_child_turns.borrow().get(receiver)
                    && *started_seq > launch_seq
                {
                    child.started = Some((turn_id.clone(), *started_seq));
                    child.live = !completed.as_ref().is_some_and(|(completed_id, completed_seq)| completed_id == turn_id && completed_seq > started_seq);
                }
                ledger.children.insert(receiver.to_owned(), child);
            }
            return;
        }
        // Summary-only launches are counted above. A summary-only observation
        // cannot be ordered against launches seen live, so it never releases work.
        if started || from_terminal_summary {
            return;
        }
        for (receiver, state) in call.obj_prop("agentsStates").map(js_entries).unwrap_or_default() {
            if state.str_prop("status").is_some_and(is_terminal_child_state) {
                if let Some(known) = ledger.children.get_mut(receiver).filter(|known| seq > known.launch_seq) {
                    known.live = false;
                }
            } else {
                // A non-terminal report is newer evidence of running work (also for a
                // child released earlier): only a child turn that starts after it and
                // then completes can release the child again.
                ledger.children.insert(receiver.to_owned(), ChildWork { launch_seq: seq, live: true, started: None });
            }
        }
    }

    /// Child-thread turn lifecycle; only a turn that started after the child's
    /// latest launch and then completed releases it.
    pub(super) fn observe_child_turn(&self, started: bool, thread_id: Option<&str>, turn_id: Option<&str>, root_id: Option<&str>) {
        let (Some(thread_id), Some(turn_id)) = (thread_id, turn_id) else { return };
        if self.pending_turns.borrow().contains_key(thread_id) {
            return;
        }
        let seq = self.next_child_work_seq();
        {
            let mut turns = self.recent_child_turns.borrow_mut();
            let mut recent = turns.shift_remove(thread_id).unwrap_or_default();
            if started {
                recent = ChildTurn { started: Some((turn_id.to_owned(), seq)), completed: None };
            } else {
                recent.completed = Some((turn_id.to_owned(), seq));
            }
            turns.insert(thread_id.to_owned(), recent);
            if turns.len() > RECENT_CHILD_TURNS_MAX {
                turns.shift_remove_index(0);
            }
        }
        let update = |child: &mut ChildWork| {
            let is_same_turn = child.started.as_ref().is_some_and(|(started_id, _)| started_id == turn_id);
            if started {
                if seq > child.launch_seq && !is_same_turn {
                    // A new child turn means its work is running again, whatever ended before.
                    child.live = true;
                    child.started = Some((turn_id.to_owned(), seq));
                    return true;
                }
            } else if child.live && is_same_turn && child.started.as_ref().is_some_and(|(_, started_seq)| *started_seq > child.launch_seq) {
                child.live = false;
                return true;
            }
            false
        };
        for pending in self.tracked_turns() {
            if let Some(child) = pending.child_work.borrow_mut().children.get_mut(thread_id) {
                update(child);
            }
        }
        let owners: Vec<_> = self
            .artifact_owners
            .borrow()
            .iter()
            .filter(|(parent_id, _)| root_id.is_none_or(|root_id| root_id == *parent_id))
            .map(|(_, owner)| owner.clone())
            .collect();
        for owner in owners {
            let changed = owner.child_work.borrow_mut().children.get_mut(thread_id).is_some_and(update);
            if changed {
                self.update_artifact_child_lease(&owner);
            }
        }
    }

    /// Both native item notifications may carry public lifecycle receipts. The
    /// journal deduplicates by native id and activity kind; neither notification
    /// can grant ownership to a foreign turn or child thread.
    pub(super) fn emit_owned_child_activity(&self, thread_id: Option<&str>, turn_id: Option<&str>, item: Option<&Value>) -> bool {
        let Some(activity) = item.and_then(codex_subagent_activity) else { return false };
        let Some(thread_id) = thread_id else { return true };
        let pending = self.match_pending_turn(thread_id, turn_id);
        let publishes = |pending: &Rc<PendingTurn>| {
            pending.app_platform_tools.borrow().as_ref().is_some_and(|tools| tools.codex_background_artifacts.is_some())
                && turn_id.is_some_and(|turn_id| pending.is_turn(turn_id))
        };
        if let Some(pending) = pending.as_ref().filter(|pending| publishes(pending)) {
            self.track_native_child_activity(&pending.child_work, &activity);
        } else if let Some(turn_id) = turn_id {
            self.settle_artifact_child(thread_id, turn_id, Some(&activity));
        }
        if pending.is_some() || self.match_goal_watcher(Some(thread_id), turn_id).is_some() {
            let mut event = activity;
            if let EngineStreamEvent::SubagentActivity { session_id, .. } = &mut event {
                *session_id = Some(thread_id.to_owned());
            }
            self.emit_engine_event(thread_id, event, pending.as_ref());
        }
        true
    }

    pub(super) fn settle_artifact_child(&self, thread_id: &str, turn_id: &str, activity: Option<&EngineStreamEvent>) {
        let Some(activity) = activity.filter(|activity| matches!(activity_parts(activity), Some(("completed" | "interrupted", ..)))) else { return };
        let owner = self.artifact_owners.borrow().get(turn_id).cloned();
        if let Some(owner) = owner.filter(|owner| owner.thread_id == thread_id && !owner.lifetime.signal().is_aborted())
            && self.track_native_child_activity(&owner.child_work, activity)
        {
            self.update_artifact_child_lease(&owner);
        }
    }

    pub(super) fn track_native_child_activity(&self, ledger: &SharedLedger, activity: &EngineStreamEvent) -> bool {
        let Some((kind, id, agent_id)) = activity_parts(activity).filter(|(kind, ..)| *kind != "interacted") else { return false };
        let mut ledger = ledger.borrow_mut();
        let receipt_id = format!("activity:{kind}:{id}");
        if ledger.seen_items.contains(&receipt_id) || (kind != "started" && !ledger.children.contains_key(agent_id)) {
            return false;
        }
        ledger.seen_items.insert(receipt_id);
        match ledger.children.get_mut(agent_id) {
            None => {
                let child = ChildWork { launch_seq: self.next_child_work_seq(), live: true, started: None };
                ledger.children.insert(agent_id.to_owned(), child);
                true
            }
            Some(child) => kind != "started" && std::mem::take(&mut child.live),
        }
    }
}

/// Persisted records sometimes omit stdout. Append a clearly
/// labelled terminal status without erasing earlier streamed logs.
async fn report_settled_command(pending: Rc<PendingTurn>, item: Value, locale: tb_engine_api::Locale) -> Res {
    let (Some(tool), Some(sink)) = (extract_codex_tool_item(&item), &pending.on_engine_event) else { return Ok(()) };
    let exit_suffix = tool.exit_code.map(|code| host_t(locale, "，退出码 {0}", &[Arg::from(code)])).unwrap_or_default();
    let native_status = item.str_prop("status");
    let key = match native_status {
        Some("declined") => "[TaroBird] 已确认命令状态：已拒绝{0}。",
        Some("failed") => "[TaroBird] 已确认命令状态：执行失败{0}。",
        _ => "[TaroBird] 已确认命令状态：已结束{0}。",
    };
    let session_id = Some(pending.thread_id.clone());
    if let (None, Some(tool_use_id)) = (&tool.output, &tool.tool_use_id) {
        let status = host_t(locale, key, &[Arg::from(exit_suffix.as_str())]);
        let progress: ToolProgress = progress(tool_use_id, status, session_id.clone());
        sink(EngineStreamEvent::ToolProgress(progress)).await?;
    }
    let result = ToolResult {
        tool_name: Some(tool.tool_name),
        tool_use_id: tool.tool_use_id,
        output: tool.output,
        is_error: Some(tool.is_error || native_status == Some("declined")),
        exit_code: tool.exit_code,
        duration_ms: tool.duration_ms,
        session_id,
        ..ToolResult::default()
    };
    sink(EngineStreamEvent::ToolResult(result)).await
}

async fn report_waiting_commands(pending: Rc<PendingTurn>, ids: Vec<String>, locale: tb_engine_api::Locale) -> Res {
    let Some(sink) = &pending.on_engine_event else { return Ok(()) };
    for id in ids {
        let text = host_t(locale, "[TaroBird] 模型服务暂时中断，正在等待已启动的命令完成，随后自动继续。", &[]);
        sink(EngineStreamEvent::ToolProgress(progress(&id, text, Some(pending.thread_id.clone())))).await?;
    }
    Ok(())
}
