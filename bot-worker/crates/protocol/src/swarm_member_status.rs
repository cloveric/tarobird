//! `src/client-protocol/swarm-member-status.ts`
use tb_js::names;

names! {
    SwarmMemberOutcome {
        Working = "working", Waiting = "waiting", Paused = "paused", Done = "done", Failed = "failed", Killed = "killed",
        Unknown = "unknown",
    }
}

pub fn is_terminal_swarm_member_state(state: SwarmMemberOutcome) -> bool {
    matches!(state, SwarmMemberOutcome::Killed | SwarmMemberOutcome::Done | SwarmMemberOutcome::Failed)
}

/// The `(English, Chinese)` text for a member's state. `active` is whether the
/// swarm itself still runs.
pub fn swarm_member_status_copy(state: SwarmMemberOutcome, active: bool) -> (&'static str, &'static str) {
    if !active && !is_terminal_swarm_member_state(state) {
        return ("Swarm ended, member outcome unconfirmed", "Swarm 已结束，成员结果未确认");
    }
    match state {
        SwarmMemberOutcome::Working => ("Working", "工作中"),
        SwarmMemberOutcome::Waiting => ("Waiting", "等待中"),
        SwarmMemberOutcome::Killed => ("Killed", "已终止"),
        SwarmMemberOutcome::Done => ("Completed", "已完成"),
        SwarmMemberOutcome::Failed => ("Failed", "失败"),
        SwarmMemberOutcome::Paused => ("Paused", "受配额暂停"),
        SwarmMemberOutcome::Unknown => ("Status unconfirmed", "状态待确认"),
    }
}
