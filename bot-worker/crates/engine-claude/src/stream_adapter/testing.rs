//! What the original's tests do with the private parts of the adapter.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use tb_engine_api::HistoryBlocked;
use tb_js::{AbortController, Deferred, Res};
use tb_protocol::approval_mode::ApprovalMode;

use super::ClaudeStreamAdapter;
use super::send::EngineOptions;
use super::types::*;
use super::worker::WorkerRequest;

/// A process a test holds on to.
#[derive(Clone)]
pub struct TestWorker(WorkerRef);

/// `{}` as a turn: only its presence counts.
fn some_turn() -> TurnRef {
    Rc::new(Turn {
        internal: false,
        host_command: false,
        goal_evidence: None,
        input_owner_key: None,
        native_admission: Cell::default(),
        native_started: Cell::default(),
        absorbed_review: Cell::default(),
        compaction_id: RefCell::default(),
        compaction_boundaries: RefCell::default(),
        locale: None,
        app_platform_tools: None,
        teamwork_background_artifact_signal: None,
        prompt_written: Cell::default(),
        turn_id: 0,
        assistant_text: RefCell::default(),
        assistant_error: RefCell::default(),
        partial_text: RefCell::default(),
        partial_thinking: RefCell::default(),
        intermediate_delivery_text: RefCell::default(),
        engine_warnings: RefCell::default(),
        outcome: Deferred::new(),
        on_settle: RefCell::default(),
        on_progress: None,
        on_approval_request: None,
        on_engine_event: None,
        approval_abort_controller: AbortController::new(),
        await_background_answer: false,
        discussion_task_receipts: RefCell::default(),
        discussion_receipt_candidates: RefCell::default(),
        abort_signal: None,
        abort_listener: RefCell::default(),
        timeout: RefCell::default(),
        silent_until: Cell::default(),
        inactivity_timeout_disabled: false,
        outstanding_tool_use_ids: RefCell::default(),
        started_at: Cell::default(),
        observed_tool_calls: Cell::default(),
        observed_tool_results: Cell::default(),
        pending_tool_names: RefCell::default(),
        last_assistant_was_no_response_placeholder: Cell::default(),
        background_completion_timer: RefCell::default(),
        foreground_task_receipts: RefCell::default(),
        command_uuid: String::new(),
        native_command: RefCell::default(),
        last_assistant_uuid: RefCell::default(),
        steers: RefCell::default(),
        send_now_requested: RefCell::default(),
        continuation: RefCell::default(),
    })
}

impl TestWorker {
    /// `worker[key] = value`
    pub fn set(&self, key: &str, value: &tb_js::Value) {
        let worker = &self.0;
        let (on, turn) = (value.as_bool() == Some(true), value.is_object().then(some_turn));
        match key {
            "retired" => worker.retired.set(on),
            "lastActivityAt" => worker.last_activity_at.set(value.as_i64().unwrap()),
            "nativeTurnOpen" => worker.native_turn_open.set(on),
            "taskNotificationTurnActive" => worker.task_notification_turn_active.set(on),
            "currentSessionId" => *worker.current_session_id.borrow_mut() = value.as_str().map(str::to_owned),
            "pendingTurn" => *worker.pending_turn.borrow_mut() = turn,
            "continuationTurn" => *worker.continuation_turn.borrow_mut() = turn,
            other => panic!("a test sets worker.{other}"),
        }
    }
}

impl ClaudeStreamAdapter {
    /// `getOrCreateWorker(sessionId, null, null, "normal", workspace)`
    pub(crate) async fn start_worker(&self, session_id: &str, workspace_path: Option<&str>) -> Res<TestWorker> {
        let request = WorkerRequest {
            agent_instructions: None,
            bridge_instructions: None,
            approval_mode: ApprovalMode::Normal,
            workspace_path,
            options: &EngineOptions::default(),
            app_tools: None,
            assert_before_child_spawn: None,
            extra_workspaces: &[],
        };
        self.get_or_create_worker(session_id, request).await.map(TestWorker)
    }

    pub(crate) fn test_history_block(&self, session_id: &str) -> Option<HistoryBlocked> {
        self.history_block(session_id)
    }

    pub(crate) fn test_prune(&self, session_id: &str, now: i64) {
        self.prune_expired_background_tasks(&self.worker(session_id).unwrap(), now);
    }

    /// `forceStopSession`
    pub(crate) fn force_stop_session(&self, session_id: &str) -> bool {
        let Some(worker) = self.worker(session_id).filter(|worker| !worker.retired.get()) else { return false };
        self.force_stop_worker(&worker);
        true
    }
}
