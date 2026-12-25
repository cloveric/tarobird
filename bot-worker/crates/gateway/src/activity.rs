//! `src/gateway/activity.ts`
use std::collections::HashSet;
use std::rc::Rc;

use tb_core_api::ServiceRuntime;
use tb_media::message_normalizer::build_core_conversation_key;

use crate::control::DrainBlocker;

/// Approval cards normally belong to an active run; count that conversation
/// once. Delegated Bus requests execute outside the conversation runtime.
pub fn gateway_active_work_count(runtime: &ServiceRuntime, delegated_requests: usize) -> usize {
    let mut conversations: HashSet<String> = runtime.active_runs.keys().into_iter().collect();
    conversations.extend(runtime.chat_queue.busy_keys());
    conversations.extend(runtime.concurrent_runs.entries().into_iter().filter(|(_, runs)| !runs.is_empty()).map(|(key, _)| key));
    for pending in runtime.pending_approvals.values() {
        conversations.insert(pending.conversation_key.clone().unwrap_or_else(|| build_core_conversation_key(&pending.chat_id, None)));
    }
    conversations.len() + delegated_requests
}

/// Ordinary choice cards are durable Hub messages and can be claimed after a
/// restart without this map. Native question and approval callbacks are in
/// memory; preserve those even if their originating turn has already returned.
pub fn gateway_drain_blockers(runtime: &ServiceRuntime, bot_id: &str) -> Vec<DrainBlocker> {
    let mut groups: Vec<DrainBlocker> = Vec::new();
    let mut add = |kind: &'static str, count: usize, conversation_key: Option<String>| {
        if count == 0 {
            return;
        }
        match groups.iter_mut().find(|group| group.kind == kind && group.conversation_key == conversation_key) {
            Some(group) => group.count += count,
            None => groups.push(DrainBlocker { bot_id: bot_id.to_owned(), conversation_key, kind, count }),
        }
    };
    for key in runtime.active_runs.keys() {
        add("run", 1, Some(key));
    }
    for (key, runs) in runtime.concurrent_runs.entries() {
        let active = runtime.active_runs.get(&key);
        let others = runs.iter().filter(|run| active.as_ref().is_none_or(|active| !Rc::ptr_eq(active, run))).count();
        add("run", others, Some(key));
    }
    for pending in runtime.pending_approvals.values() {
        let key = pending.conversation_key.clone().unwrap_or_else(|| build_core_conversation_key(&pending.chat_id, None));
        add(if pending.async_question.is_some() { "async_question" } else { "approval" }, 1, Some(key));
    }
    for key in runtime.chat_queue.busy_keys() {
        add("queue", 1, Some(key));
    }
    for key in runtime.pending_batches.keys() {
        add("batch", 1, Some(key));
    }
    add("queue", runtime.queue_cards.len(), None);
    add("native_choice", runtime.choice_cards.values().iter().filter(|card| !card.resolved.get() && card.answer_active_turn.is_some()).count(), None);
    groups
}
