//! One frame after another per session, and whose native turn each belongs to.
use std::rc::Rc;

use tb_engine_api::{EngineStreamEvent, ToolUse};
use tb_js::json::ValueExt;
use tb_js::{Deferred, Promise, Res, Value, spawn};

use super::Adapter;
use super::jobs::BackgroundEnd;
use super::parse::{NOTHING, ToolCall, object, parse_json_value, text_from_content, whole};
use super::state::{Claim, GoalWatcher, Owner, PendingTurn, Routing, Target, clear};
use crate::deepseek_harness_protocol::{Payload, ServerRequest};

impl Adapter {
    pub(super) fn enqueue_frame(&self, frame: ServerRequest) -> Promise<()> {
        self.cancel_idle_check();
        if self.recovering.get() {
            self.buffered_frames.borrow_mut().push(frame);
            return Promise::resolved(());
        }
        self.enqueue_frame_now(frame)
    }

    pub(super) fn enqueue_frame_now(&self, frame: ServerRequest) -> Promise<()> {
        let session_id = frame.payload.session_id().unwrap_or("__host__").to_owned();
        let handled = Deferred::new();
        let next = handled.promise();
        let previous = self.event_chains.borrow_mut().insert(session_id.clone(), next.clone());
        let this = self.strong();
        let own = next.clone();
        spawn(async move {
            if let Some(previous) = previous {
                let _ = previous.await;
            }
            if let Err(error) = this.handle_frame(&frame).await {
                this.fail_session(&session_id, &error);
            }
            let last = this.event_chains.borrow().get(&session_id).is_some_and(|last| last.same(&own));
            if last {
                this.event_chains.borrow_mut().remove(&session_id);
                this.schedule_idle_check();
            }
            handled.resolve(());
        });
        next
    }

    async fn handle_frame(&self, frame: &ServerRequest) -> Res {
        let payload = match &frame.payload {
            Payload::AssistantPrefix { session_id, prefix } => return self.handle_assistant_prefix(session_id, prefix).await,
            Payload::Event { session_id, record } => {
                return match object(record.prop("event")) {
                    Some(event) if !session_id.is_empty() => self.handle_session_event(session_id, event).await,
                    _ => Ok(()),
                };
            }
            Payload::Projection { session_id, key, value, seq } => return self.handle_projection(session_id, key, value, *seq).await,
            Payload::Other(payload) => payload,
        };
        match payload.str_prop("type") {
            Some("session/jobs") => self.handle_jobs(payload).await,
            Some("approval/requested") => self.handle_approval(&frame.rpc_id, payload).await,
            Some("question/requested") => self.handle_question(&frame.rpc_id, payload).await,
            Some("stream/error") => {
                self.handle_stream_error(payload);
                Ok(())
            }
            Some("host/agent-error") => {
                self.handle_host_agent_error(payload);
                Ok(())
            }
            Some("host/session-removed") => self.handle_host_session_removed(payload).await,
            _ => Ok(()),
        }
    }

    pub(super) async fn handle_session_event(&self, session_id: &str, event: &Value) -> Res {
        let kind = event.str_prop("type").unwrap_or_default();
        let data = object(event.prop("data")).unwrap_or(NOTHING);
        let seq = whole(event, "seq");
        if let Some(seq) = seq {
            let mut seqs = self.event_seqs.borrow_mut();
            match seqs.get_mut(session_id) {
                Some(prior) if seq <= *prior => return Ok(()),
                Some(prior) => *prior = seq,
                None if seq <= -1 => return Ok(()),
                None => {
                    seqs.insert(session_id.to_owned(), seq);
                }
            }
        }

        if matches!(kind, "job/registered" | "job/settled") {
            self.gateway().command_runs(&format!("{session_id}:{}", data.str_prop("jobId").unwrap_or_default()), kind == "job/registered");
        }

        if let Some(subagent) = self.subagent(session_id) {
            return self.handle_subagent_session_event(&subagent, kind, data).await;
        }
        match kind {
            "subagent/catalog" => return self.handle_subagent_catalog(session_id, data).await,
            "turn/start" => {
                if let Some(turn) = whole(data, "turn") {
                    self.start_native_turn(session_id, turn);
                }
                return Ok(());
            }
            "user/message" => return self.handle_user_message(session_id, data, seq).await,
            "job/registered" | "job/settled" => return self.handle_job_event(session_id, data, kind == "job/registered").await,
            "goal/change" => {
                self.handle_goal_change(session_id, data).await;
                return Ok(());
            }
            "tool/result" => self.leave_jobs_in_background(session_id, data).await?,
            _ => {}
        }

        let turn = whole(data, "turn");
        // Maintenance events must belong to an established native turn. Inferring
        // ownership here could attach a late/foreign compaction to the current run.
        let maintenance = matches!(kind, "compaction/start" | "compaction/end");
        if let Some(turn) = turn.filter(|_| !maintenance) {
            self.assign_turn(session_id, turn);
        }
        let claim = turn.and_then(|turn| self.claim_of_turn(session_id, turn));
        let target = claim.as_ref().and_then(|claim| self.target_for_claim(session_id, claim));
        if claim.is_none() {
            if kind == "turn/end" {
                self.finish_routed_turn(session_id, turn);
            }
            return Ok(());
        }
        if let Some(Target::Turn(pending)) = &target {
            if kind == "turn/end" && seq.is_some() {
                pending.history_turn_end_seq.set(seq);
            }
            self.note_turn_activity(pending);
        }

        if maintenance {
            let Some(id) = data.str_prop("compactionId").filter(|id| !id.is_empty()) else { return Ok(()) };
            let status = match kind {
                "compaction/start" => "started",
                _ if data.str_prop("error").is_some() => "failed",
                _ => "completed",
            };
            let Some(target) = target else { return Ok(()) };
            let event = EngineStreamEvent::ContextCompaction {
                id: id.to_owned(),
                status: status.to_owned(),
                checkpoint: None,
                duration_ms: None,
                session_id: Some(session_id.to_owned()),
            };
            return self.emit_to(&target, event).await;
        }

        if kind == "tool/call" {
            return self.handle_tool_call(session_id, target.as_ref(), turn, data).await;
        }
        match target {
            Some(Target::Turn(pending)) => match kind {
                "assistant/chunk" => self.handle_assistant_chunk(&pending, data).await,
                "assistant/message" => self.handle_assistant_message(&pending, data).await,
                "tool/result" => self.handle_tool_result(&pending, data).await,
                "turn/end" => {
                    self.handle_turn_end(&pending, data);
                    self.finish_routed_turn(session_id, turn);
                    Ok(())
                }
                _ => Ok(()),
            },
            other => {
                if let Some(Target::Goal(watcher)) = other {
                    self.handle_goal_turn_event(&watcher, kind, data).await?;
                }
                if kind == "turn/end" {
                    if claim.is_some_and(|claim| claim.owner == Owner::Background && self.watcher_for_claim(session_id, &claim).is_some())
                        && self.open_turn(session_id) == turn
                    {
                        let end = match data.prop("reason").and_then(|reason| reason.str_prop("kind")) {
                            Some("completed") => BackgroundEnd::Completed,
                            Some("aborted") => BackgroundEnd::Aborted,
                            _ => BackgroundEnd::Failed,
                        };
                        if end != BackgroundEnd::Completed || !self.has_background_goal(session_id) {
                            self.finish_background_turn(session_id, end).await;
                        }
                    }
                    self.finish_routed_turn(session_id, turn);
                }
                Ok(())
            }
        }
    }

    async fn handle_tool_call(&self, session_id: &str, target: Option<&Target>, turn: Option<i64>, data: &Value) -> Res {
        let named = |key| data.str_prop(key).filter(|text| !text.is_empty());
        let (Some(call_id), Some(name)) = (named("callId"), named("name")) else { return Ok(()) };
        let call = Rc::new(ToolCall { name: name.to_owned(), input: parse_json_value(data.prop("arguments")) });
        if name == "subagent" {
            self.record_pending_subagent_call(session_id, call_id, call.input.as_ref());
        }
        let Some(target) = target else { return Ok(()) };
        target.transcript().calls.borrow_mut().insert(call_id.to_owned(), call.clone());
        if let Target::Turn(pending) = target {
            pending.outstanding_calls.borrow_mut().insert(call_id.to_owned());
            self.note_turn_activity(pending);
            if turn.is_some_and(|turn| pending.active_turns.borrow().contains(&turn)) {
                self.arm_office_tool_timeout(pending, call_id, name);
            }
        }
        let event = ToolUse {
            tool_name: name.to_owned(),
            tool_input: call.input.clone(),
            tool_use_id: Some(call_id.to_owned()),
            session_id: Some(session_id.to_owned()),
        };
        self.emit_to(target, EngineStreamEvent::ToolUse(event)).await
    }

    fn start_native_turn(&self, session_id: &str, turn: i64) {
        self.with_routing(session_id, |routing| {
            routing.open_turn = Some(turn);
            routing.owners.remove(&turn);
            routing.claims.remove(&turn);
            routing.origins.remove(&turn);
            routing.pending_starts.insert(turn);
        });
        if let Some(inferred) = self.infer_current_claim(session_id) {
            self.with_routing(session_id, |routing| routing.owners.insert(turn, inferred.owner));
            self.handle_routed_turn_start(session_id, turn, inferred.owner);
        }
    }

    async fn handle_user_message(&self, session_id: &str, data: &Value, seq: Option<i64>) -> Res {
        let source = data.prop("source").unwrap_or(NOTHING);
        let source_kind = source.str_prop("kind");
        if source_kind == Some("subagent-settled") {
            self.handle_subagent_settled(data).await?;
        }
        if source_kind == Some("tool-jobs") {
            self.start_job_turn(session_id, &text_from_content(data.prop("content")));
        }
        let rpc_id = source.str_prop("rpcId").filter(|id| !id.is_empty());
        let owner = match source_kind {
            Some("goal") if source.f64_prop("round").is_some_and(|round| round > 0.0) => Owner::Goal,
            Some("user") if rpc_id.is_some() => Owner::Foreground,
            _ => return Ok(()),
        };
        let open = self.routing.borrow().get(session_id).and_then(|routing| routing.open_turn.filter(|turn| !routing.origins.contains(turn)));
        let Some(turn) = open else { return Ok(()) };
        let pending = self.pending(session_id);
        let matches = owner == Owner::Goal || pending.as_ref().is_some_and(|pending| rpc_id == Some(&pending.claim.id));
        if matches {
            self.with_routing(session_id, |routing| routing.origins.insert(turn));
        }
        let prior = self.claim_of_turn(session_id, turn).filter(|prior| !matches || prior.owner != owner);
        if let Some(prior) = prior {
            match self.target_for_claim(session_id, &prior) {
                Some(Target::Turn(pending)) if pending.active_turns.borrow_mut().remove(&turn) => {
                    pending.turns_started.set(pending.turns_started.get() - 1);
                }
                // A goal goes on; only this turn is no longer its own.
                _ if prior.owner == Owner::Background && self.has_background_goal(session_id) => {}
                Some(Target::Goal(_)) if prior.owner == Owner::Background => self.finish_background_turn(session_id, BackgroundEnd::Merged).await,
                Some(Target::Goal(watcher)) if watcher.active_turns.borrow_mut().remove(&turn) => {
                    self.settle_goal_after_final_turn(&watcher);
                }
                _ => {}
            }
            self.with_routing(session_id, |routing| {
                routing.claims.remove(&turn);
                routing.pending_starts.insert(turn);
            });
        }
        let goal = self.model_goals.borrow().get(session_id).filter(|_| owner == Owner::Goal && self.watcher(session_id).is_none()).cloned();
        if let Some(goal) = goal {
            self.with_routing(session_id, |routing| routing.owners.remove(&turn));
            self.start_background_turn(session_id, (&goal.id, &goal.label, "killed"), &goal.origin, true);
            return Ok(());
        }
        self.with_routing(session_id, |routing| routing.owners.insert(turn, owner));
        // A late stopped request is known foreground work, but does not
        // belong to the new pending message. Never adopt it by source kind.
        // Keep the start marker: carried steering may precede this turn's
        // exact queued input, which can still establish its own identity.
        if !matches {
            return Ok(());
        }
        if let Some(pending) = pending.filter(|_| owner == Owner::Foreground) {
            pending.input_seen.set(true);
            // This event names the prompt by the request id this adapter gave it: the entry is this input's, by Harness's own record.
            pending.history_input_seq.set(pending.history_input_seq.get().or(seq));
        }
        self.handle_routed_turn_start(session_id, turn, owner);
        Ok(())
    }

    pub(super) fn with_routing<T>(&self, session_id: &str, change: impl FnOnce(&mut Routing) -> T) -> T {
        let mut routing = self.routing.borrow_mut();
        if !routing.contains_key(session_id) {
            routing.insert(session_id.to_owned(), Routing::default());
        }
        change(routing.get_mut(session_id).unwrap_or_else(|| unreachable!("inserted above")))
    }

    pub(super) fn open_turn(&self, session_id: &str) -> Option<i64> {
        self.routing.borrow().get(session_id)?.open_turn
    }

    pub(super) fn claim_of_turn(&self, session_id: &str, turn: i64) -> Option<Rc<Claim>> {
        self.routing.borrow().get(session_id)?.claims.get(&turn).cloned()
    }

    /// Gives a turn without an owner to the run it can only belong to.
    fn assign_turn(&self, session_id: &str, turn: i64) {
        if self.routing.borrow().get(session_id).is_some_and(|routing| routing.owners.contains_key(&turn)) {
            return;
        }
        if let Some(inferred) = self.infer_current_claim(session_id) {
            self.with_routing(session_id, |routing| routing.owners.insert(turn, inferred.owner));
            self.handle_routed_turn_start(session_id, turn, inferred.owner);
        }
    }

    pub(super) fn active_claim_for_session(&self, session_id: &str) -> Option<Rc<Claim>> {
        if let Some(routing) = self.routing.borrow().get(session_id)
            && let Some(turn) = routing.open_turn
        {
            if let Some(claim) = routing.claims.get(&turn) {
                return Some(claim.clone());
            }
            if routing.owners.contains_key(&turn) {
                // The turn is known but could not be bound. Do not guess and route a
                // late request into a newer task in the same session.
                return None;
            }
        }
        self.infer_current_claim(session_id)
    }

    fn infer_current_claim(&self, session_id: &str) -> Option<Rc<Claim>> {
        let pending = self.pending(session_id).filter(|pending| !pending.settled.get());
        let watcher = self.watcher(session_id).filter(|watcher| !watcher.settled.get());
        match (pending, watcher) {
            (Some(pending), None) => pending.input_seen.get().then(|| pending.claim.clone()),
            (None, Some(watcher)) => Some(watcher.claim.clone()),
            _ => None,
        }
    }

    fn current_claim_for_owner(&self, session_id: &str, owner: Owner) -> Option<Rc<Claim>> {
        match owner {
            Owner::Foreground => self.pending(session_id).filter(|pending| !pending.settled.get()).map(|pending| pending.claim.clone()),
            Owner::Goal => self.watcher(session_id).filter(|watcher| !watcher.settled.get()).map(|watcher| watcher.claim.clone()),
            Owner::Background => None,
        }
    }

    pub(super) fn pending_for_claim(&self, session_id: &str, claim: &Claim) -> Option<Rc<PendingTurn>> {
        if claim.owner != Owner::Foreground {
            return None;
        }
        self.pending(session_id).filter(|pending| pending.claim.id == claim.id && !pending.settled.get())
    }

    pub(super) fn watcher_for_claim(&self, session_id: &str, claim: &Claim) -> Option<Rc<GoalWatcher>> {
        let watcher = match claim.owner {
            Owner::Goal => self.watcher(session_id),
            Owner::Background => self.background_turn(session_id).map(|background| background.watcher.clone()),
            Owner::Foreground => None,
        };
        watcher.filter(|watcher| watcher.claim.id == claim.id && !watcher.settled.get())
    }

    /// The run of this claim while it is not over.
    pub(super) fn target_for_claim(&self, session_id: &str, claim: &Claim) -> Option<Target> {
        match claim.owner {
            Owner::Foreground => self.pending_for_claim(session_id, claim).map(Target::Turn),
            Owner::Goal | Owner::Background => self.watcher_for_claim(session_id, claim).map(Target::Goal),
        }
    }

    fn handle_routed_turn_start(&self, session_id: &str, turn: i64, owner: Owner) {
        let current = self.current_claim_for_owner(session_id, owner);
        let (had_pending_start, claim) = self.with_routing(session_id, |routing| {
            let had_pending_start = routing.pending_starts.remove(&turn);
            if let Some(current) = current {
                routing.claims.entry(turn).or_insert(current);
            }
            (had_pending_start, routing.claims.get(&turn).cloned())
        });
        if owner == Owner::Goal
            && let Some(watcher) = self.watcher(session_id)
            && claim.as_ref().is_some_and(|claim| claim.id == watcher.claim.id)
            && watcher.active_turns.borrow_mut().insert(turn)
        {
            drop(watcher.final_text.take());
        }
        if !had_pending_start || owner != Owner::Foreground {
            return;
        }
        let Some(pending) = claim.and_then(|claim| self.pending_for_claim(session_id, &claim)) else { return };
        pending.turns_started.set(pending.turns_started.get() + 1);
        pending.active_turns.borrow_mut().insert(turn);
        if pending.turns_started.get() > 1 {
            pending.needs_background_review.set(false);
            pending.awaiting_review.set(false);
            clear(&pending.background_timer);
        }
    }

    fn finish_routed_turn(&self, session_id: &str, turn: Option<i64>) {
        let Some(turn) = turn else { return };
        if !self.routing.borrow().contains_key(session_id) {
            return;
        }
        if let Some(watcher) = self.watcher(session_id)
            && self.claim_of_turn(session_id, turn).is_some_and(|claim| claim.id == watcher.claim.id)
        {
            watcher.active_turns.borrow_mut().remove(&turn);
            self.settle_goal_after_final_turn(&watcher);
        }
        let mut routing = self.routing.borrow_mut();
        let Some(session) = routing.get_mut(session_id) else { return };
        session.owners.remove(&turn);
        session.claims.remove(&turn);
        session.pending_starts.remove(&turn);
        session.origins.remove(&turn);
        if session.open_turn == Some(turn) {
            session.open_turn = None;
        }
        if session.owners.is_empty() && session.pending_starts.is_empty() && session.open_turn.is_none() {
            routing.remove(session_id);
        }
    }
}
