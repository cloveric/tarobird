//! Whose turn a notification or a server request belongs to.
use std::rc::Rc;

use tb_js::json::ValueExt;
use tb_js::{Value, json};

use super::turn::{GoalWatcher, HeldLine, PendingTurn};
use super::{CodexAppServerAdapter, readers};
use crate::codex_permissions::denied_codex_permissions;

/// Cap on raw turn-scoped JSON-RPC lines held while a turn id is not yet confirmed
/// (only reachable while a /goal pursuit shares the thread).
const HELD_LINES_MAX: usize = 200;
const HELD_LINES_MAX_BYTES: usize = 2 * 1024 * 1024;

/// Server requests whose handlers can route to a goal owner. Replaying one is
/// safe: none of these handlers fails the thread's ordinary turn.
fn is_goal_owned_server_request(method: &str) -> bool {
    matches!(
        method,
        "item/tool/requestUserInput"
            | "mcpServer/elicitation/request"
            | "item/permissions/requestApproval"
            | "item/commandExecution/requestApproval"
            | "execCommandApproval"
            | "item/fileChange/requestApproval"
            | "applyPatchApproval"
    )
}

/// The id of a message that wants an answer.
pub(super) fn request_id(message: &Value) -> Option<&Value> {
    message.prop("id").filter(|id| id.is_number() || id.is_string())
}

impl CodexAppServerAdapter {
    pub(super) fn is_retired(&self, thread_id: &str, turn_id: &str) -> bool {
        self.retired_turn_ids.borrow().has(thread_id, turn_id)
    }

    pub(super) fn is_settled(&self, thread_id: &str, turn_id: &str) -> bool {
        self.settled_turn_ids.borrow().has(thread_id, turn_id)
    }

    pub(super) fn remember_retired_turn(&self, thread_id: &str, turn_id: &str) {
        self.retired_turn_ids.borrow_mut().add(thread_id, turn_id);
    }

    pub(super) fn pending_turn(&self, thread_id: &str) -> Option<Rc<PendingTurn>> {
        self.pending_turns.borrow().get(thread_id).cloned()
    }

    pub(super) fn goal_watcher(&self, thread_id: &str) -> Option<Rc<GoalWatcher>> {
        self.goal_watchers.borrow().get(thread_id).cloned()
    }

    pub(super) fn is_watched_by(&self, thread_id: &str, watcher: &Rc<GoalWatcher>) -> bool {
        self.goal_watchers.borrow().get(thread_id).is_some_and(|current| Rc::ptr_eq(current, watcher))
    }

    pub(super) fn owns_thread(&self, pending: &Rc<PendingTurn>) -> bool {
        self.pending_turns.borrow().get(&pending.thread_id).is_some_and(|current| Rc::ptr_eq(current, pending))
    }

    /// Every turn that has not settled, each once, in the order they began.
    pub(super) fn tracked_turns(&self) -> Vec<Rc<PendingTurn>> {
        let mut turns: Vec<Rc<PendingTurn>> = self.pending_turns.borrow().values().cloned().collect();
        for turn in self.pending_turns_by_turn_id.borrow().values() {
            if !turns.iter().any(|known| Rc::ptr_eq(known, turn)) {
                turns.push(turn.clone());
            }
        }
        turns
    }

    fn is_wake(&self, thread_id: &str, turn_id: &str) -> bool {
        self.artifact_wakes.borrow().get(thread_id).is_some_and(|wake| wake.turn_id == turn_id)
    }

    /// Resolves which pending turn a thread-scoped notification belongs to.
    ///
    /// - A known turn id wins: it still matches a turn that no longer owns the thread.
    /// - While the pending turn's own id is unknown (the window between turn/start
    ///   being written and its response/turn/started arriving) the thread's pending
    ///   turn owns every notification, preserving the previous behavior.
    /// - A known-but-different turn id gives `None`: the notification belongs to
    ///   another turn on the same thread (a /goal pursuit runs outside the chat queue
    ///   and emits the same turn/* and item/* notifications), so it must not append
    ///   deltas to — or settle — the user's turn.
    pub(super) fn match_pending_turn(&self, thread_id: &str, turn_id: Option<&str>) -> Option<Rc<PendingTurn>> {
        self.match_turn(thread_id, turn_id, true)
    }

    /// `match_pending_turn` without giving an unidentified turn this id.
    pub(super) fn find_pending_turn(&self, thread_id: &str, turn_id: Option<&str>) -> Option<Rc<PendingTurn>> {
        self.match_turn(thread_id, turn_id, false)
    }

    fn match_turn(&self, thread_id: &str, turn_id: Option<&str>, adopt: bool) -> Option<Rc<PendingTurn>> {
        let Some(turn_id) = turn_id else {
            // No id on the notification: thread ownership is all we have.
            return self.pending_turn(thread_id);
        };
        if self.is_retired(thread_id, turn_id)
            || self.is_settled(thread_id, turn_id)
            || self.is_wake(thread_id, turn_id)
            || self.artifact_owners.borrow().get(turn_id).is_some_and(|owner| owner.thread_id == thread_id)
        {
            return None;
        }
        let by_turn_id = self.pending_turns_by_turn_id.borrow().get(turn_id).cloned();
        if let Some(turn) = by_turn_id {
            return (turn.thread_id == thread_id).then_some(turn);
        }
        let pending = self.pending_turn(thread_id)?;
        if pending.has_turn_id() {
            return pending.is_turn(turn_id).then_some(pending);
        }
        // The turn's own id is not registered yet (its `turn/start` response has
        // not landed). Adopting an id-bearing notification here is exactly how a
        // concurrent /goal pursuit's output settled the user's turn — the goal's
        // turn is NOT in pending_turns_by_turn_id (it isn't a pending turn at all), so
        // an "is this id taken?" test can never see it. While a pursuit owns this
        // thread the id-correlated `turn/start` response is the only authority,
        // matching the same rule the `turn/started` handler already applies.
        //
        // A pursuit shares this thread, so an id-bearing notification may be the
        // GOAL's — adopting the id is how the goal's output used to settle the
        // user's turn. But dropping it is equally wrong: the turn's OWN early
        // notifications arrive here too, and discarding a `turn/completed` left a
        // finished turn hanging until it timed out. Defer instead; the caller
        // buffers the raw line and replays it once the id-correlated
        // `turn/start` response says whose it is.
        if !adopt || self.goal_watchers.borrow().contains_key(thread_id) {
            return None;
        }
        self.register_turn_id(&pending, turn_id);
        Some(pending)
    }

    /// A server request no pending turn owns may belong to the autonomous /goal
    /// pursuit, but only by the watcher's exact live native turn id. Missing,
    /// finished, retired, foreign or still-ambiguous ids (an ordinary turn/start on
    /// this thread has not answered yet) fail closed.
    pub(super) fn match_goal_watcher(&self, thread_id: Option<&str>, turn_id: Option<&str>) -> Option<Rc<GoalWatcher>> {
        let (thread_id, turn_id) = (thread_id?, turn_id?);
        if self.is_retired(thread_id, turn_id)
            || self.pending_turns_by_turn_id.borrow().contains_key(turn_id)
            || self.unresolved_turn_starts.borrow().contains_key(thread_id)
        {
            return None;
        }
        self.goal_watcher(thread_id).filter(|watcher| !watcher.stopping.get() && !watcher.interactions.signal().is_aborted() && watcher.is_active_turn(turn_id))
    }

    /// While a /goal pursuit or native App tools share a thread, an event or request can
    /// belong either to the pursuit or to a user turn whose own id has not been
    /// confirmed yet. Neither routing it nor dropping it is safe, so hold the
    /// line on the pending turn and replay it once `turn/start` resolves the id.
    /// Bounded so a wedged pursuit cannot grow it without limit.
    ///
    /// Gives the message back when it need not wait.
    pub(super) fn hold_unidentified_turn_line(&self, message: Value, bytes: usize) -> Option<Value> {
        if self.goal_watchers.borrow().is_empty()
            && self.unresolved_turn_starts.borrow().is_empty()
            && !self.pending_turns.borrow().values().any(|turn| turn.has_app_tools() && !turn.has_turn_id())
        {
            return Some(message);
        }
        let Some(pending) = self.holding_turn(&message) else { return Some(message) };
        let (count, held_bytes) = (pending.held_lines.borrow().len(), pending.held_bytes());
        pending.held_lines.borrow_mut().push(HeldLine { message, bytes });
        if count >= HELD_LINES_MAX || held_bytes + bytes > HELD_LINES_MAX_BYTES {
            let message = format!(
                "Codex app-server unidentified turn event buffer exceeded its safety limit (max {HELD_LINES_MAX} lines / {HELD_LINES_MAX_BYTES} bytes)"
            );
            self.drain_unidentified_turn_lines(&pending, &message);
            self.fail_pending_turn(&pending.thread_id, &message);
        }
        None
    }

    fn holding_turn(&self, message: &Value) -> Option<Rc<PendingTurn>> {
        message.str_prop("method")?;
        let params = message.prop("params");
        let (thread_id, turn_id) = (readers::thread_id(params)?, readers::turn_id(params)?);
        if self.is_retired(thread_id, turn_id) {
            return None;
        }
        let unresolved = self.unresolved_turn_starts.borrow().get(thread_id).and_then(|starts| starts.first().cloned());
        let pending = unresolved.or_else(|| self.pending_turn(thread_id))?;
        let shares_thread = self.goal_watchers.borrow().contains_key(thread_id) || pending.has_app_tools() || pending.aborted_before_turn_id.get();
        (!pending.has_turn_id() && shares_thread && !self.pending_turns_by_turn_id.borrow().contains_key(turn_id)).then_some(pending)
    }

    /// Replay this turn's buffered lines and explicitly settle mismatched RPC requests.
    pub(super) fn flush_unidentified_turn_lines(&self, pending: &Rc<PendingTurn>) {
        let held = std::mem::take(&mut *pending.held_lines.borrow_mut());
        for HeldLine { message, .. } in held {
            let params = message.prop("params");
            let (thread_id, turn_id) = (readers::thread_id(params), readers::turn_id(params));
            let method = message.str_prop("method").unwrap_or_default();
            let is_own = turn_id.is_some_and(|turn_id| pending.is_turn(turn_id));
            // Once the foreground response establishes identity, replay goal
            // notifications too. Dropping them lost goal start/end boundaries.
            if is_own
                || message.prop("id").is_none()
                || (method == "item/tool/call" && self.artifact_owner(thread_id, turn_id).is_some())
                // No longer ambiguous: it names the pursuit's exact live turn.
                || (is_goal_owned_server_request(method) && self.match_goal_watcher(thread_id, turn_id).is_some())
            {
                self.handle_message(message);
            } else {
                self.settle_unmatched_server_request(&message, "No matching pending Codex turn");
            }
        }
    }

    /// A turn can be evicted (/stop, timeout, failed turn/start, unsupported request)
    /// while it still holds buffered lines whose owner was never resolved. Dropping
    /// buffered NOTIFICATIONS is harmless, but a buffered server REQUEST leaves the
    /// app-server waiting on a response that will now never arrive — wedging the
    /// /goal pursuit that issued it. Settle them exactly as the unmatched path does.
    pub(super) fn drain_unidentified_turn_lines(&self, pending: &PendingTurn, message: &str) {
        let held = std::mem::take(&mut *pending.held_lines.borrow_mut());
        for line in held {
            if pending.aborted_before_turn_id.get() && line.message.prop("id").is_none() {
                let fits = pending.held_lines.borrow().len() < HELD_LINES_MAX && pending.held_bytes() + line.bytes <= HELD_LINES_MAX_BYTES;
                if fits {
                    pending.held_lines.borrow_mut().push(line);
                }
                continue;
            }
            self.settle_unmatched_server_request(&line.message, message);
        }
    }

    /// Answers a request nobody can handle, so that Codex does not wait for it.
    pub(super) fn settle_unmatched_server_request(&self, message: &Value, reason: &str) {
        let (Some(id), Some(method)) = (request_id(message), message.str_prop("method")) else { return };
        let result = match method {
            "item/tool/requestUserInput" => json!({ "answers": {} }),
            "item/tool/call" => json!({ "success": false, "contentItems": [{ "type": "inputText", "text": reason }] }),
            "mcpServer/elicitation/request" => json!({ "action": "cancel" }),
            "item/permissions/requestApproval" => denied_codex_permissions(),
            "item/commandExecution/requestApproval" | "execCommandApproval" | "item/fileChange/requestApproval" | "applyPatchApproval" => {
                json!({ "decision": "cancel" })
            }
            _ => return self.reject_server_request(id, reason),
        };
        self.respond_to_server_request(id, result);
    }

    pub(super) fn register_turn_id(&self, pending: &Rc<PendingTurn>, turn_id: &str) {
        if pending.is_turn(turn_id) {
            return;
        }
        self.forget_turn_id(pending);
        *pending.turn_id.borrow_mut() = Some(turn_id.to_owned());
        self.pending_turns_by_turn_id.borrow_mut().insert(turn_id.to_owned(), pending.clone());
        self.flush_unidentified_turn_lines(pending);
        if pending.scoped_stop_requested.get() && !self.is_settled(&pending.thread_id, turn_id) {
            self.interrupt_turn(&pending.thread_id, Some(turn_id));
        }
    }

    pub(super) fn forget_turn_id(&self, pending: &Rc<PendingTurn>) {
        let Some(turn_id) = pending.turn_id() else { return };
        let mut by_turn_id = self.pending_turns_by_turn_id.borrow_mut();
        if by_turn_id.get(&turn_id).is_some_and(|known| Rc::ptr_eq(known, pending)) {
            by_turn_id.shift_remove(&turn_id);
        }
    }

    /// True while the turn is still tracked (owns its thread, or is a displaced turn
    /// still reachable by its turn id), i.e. it has not settled yet.
    pub(super) fn is_tracked(&self, pending: &Rc<PendingTurn>) -> bool {
        self.owns_thread(pending)
            || pending.turn_id().is_some_and(|turn_id| self.pending_turns_by_turn_id.borrow().get(&turn_id).is_some_and(|known| Rc::ptr_eq(known, pending)))
    }
}
