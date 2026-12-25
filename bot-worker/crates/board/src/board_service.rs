//! `src/state/board-service.ts`, the operations the worker calls.
use tb_js::{JsError, Res, re};

use crate::board_store::{
    BoardCompletionResult, BoardMutationOptions, BoardPlanInput, BoardReadyResult, BoardReviewInput, BoardStore, BoardTaskCardUpdate, BoardTaskInput,
    BoardTaskRecord, BoardTaskStatus, BoardTaskWorkspace, BoardWipLimits, BoardWipLimitsPatch, RecoverStaleRunsInput,
};

/// The class of every error that leaves `BoardService`; `code()` tells them
/// apart, as does the first of the two classes.
pub const BOARD_DOMAIN_ERROR: &str = "BoardDomainError";

fn domain_error(classes: &'static [&'static str], code: &str, error: JsError) -> JsError {
    JsError::class(classes, error.message()).with_code(code).with_cause(error)
}

pub(crate) fn classify_board_error(error: JsError) -> JsError {
    if error.is(BOARD_DOMAIN_ERROR) {
        return error;
    }
    let message = error.message();
    if re!("board (?:task|checklist item|run|attachment) not found|board not found", "i").test(message) {
        return domain_error(&["BoardNotFoundError", BOARD_DOMAIN_ERROR], "BOARD_NOT_FOUND", error);
    }
    if re!("stale revision", "i").test(message) {
        return domain_error(&["BoardStaleRevisionError", BOARD_DOMAIN_ERROR], "BOARD_STALE_REVISION", error);
    }
    if re!("WIP limit", "i").test(message) {
        return domain_error(&["BoardWipLimitError", BOARD_DOMAIN_ERROR], "BOARD_WIP_LIMIT", error);
    }
    if re!("claim conflict|already claimed|claim expired|active claim|lease token", "i").test(message) {
        return domain_error(&["BoardClaimConflictError", BOARD_DOMAIN_ERROR], "BOARD_CLAIM_CONFLICT", error);
    }
    if re!("dependency cycle|parent cycle|unmet dependencies|cannot depend on itself|cannot be its own parent|unknown board plan dependency|parent and child|dependency tasks must belong", "i").test(message) {
        return domain_error(&["BoardDependencyConflictError", BOARD_DOMAIN_ERROR], "BOARD_DEPENDENCY_CONFLICT", error);
    }
    if re!("already running|cannot be (?:started|completed|marked ready|scheduled|promoted|blocked|unblocked|edited|reassigned|linked|deleted)|must be .* before (?:starting|claiming)|has no running run|is not in review|does not require review|cannot request review|cannot reopen review|is not archived|already archived|schedule is not due", "i").test(message) {
        return domain_error(&["BoardInvalidTransitionError", BOARD_DOMAIN_ERROR], "BOARD_INVALID_TRANSITION", error);
    }
    if re!("SQLITE_|Kanban database|repository transaction|invalid board store state|schema version", "i").test(message) {
        return domain_error(&["BoardStorageError", BOARD_DOMAIN_ERROR], "BOARD_STORAGE", error);
    }
    if re!("outside the instance state|escapes the asset root|symbolic link|non-symbolic-link", "i").test(message) {
        return domain_error(&["BoardAuthorizationError", BOARD_DOMAIN_ERROR], "BOARD_AUTHORIZATION", error);
    }
    if re!(r"required|invalid board|must be absolute|at most \d+ tasks|duplicate board|already exists|confirmation must exactly match|must be a (?:positive|non-negative)|oversized|size mismatch|hash mismatch|unsupported board import|idempotency key", "i").test(message) {
        return domain_error(&["BoardValidationError", BOARD_DOMAIN_ERROR], "BOARD_VALIDATION", error);
    }
    domain_error(&[BOARD_DOMAIN_ERROR], "BOARD_OPERATION_FAILED", error)
}

/// Shared application boundary used by Telegram, Lark, CLI, Web and model
/// tools: `BoardStore` with classified errors.
#[derive(Clone)]
pub struct BoardService {
    store: BoardStore,
}

/// `runBoardOperation(() => this.store.method(...))` for every operation.
macro_rules! operations {
    ($($name:ident($($arg:ident: $kind:ty),*) -> $result:ty;)*) => {
        impl BoardService {
            $(pub async fn $name(&self, $($arg: $kind),*) -> Res<$result> {
                self.store.$name($($arg),*).await.map_err(classify_board_error)
            })*
        }
    };
}

operations! {
    list_tasks(status: Option<BoardTaskStatus>) -> Vec<BoardTaskRecord>;
    get_task(id: &str) -> Option<BoardTaskRecord>;
    create_task(input: BoardTaskInput, options: BoardMutationOptions) -> BoardTaskRecord;
    update_task_card(id: &str, update: BoardTaskCardUpdate, options: BoardMutationOptions) -> BoardTaskRecord;
    append_acceptance_criterion(id: &str, criterion: &str, options: BoardMutationOptions) -> BoardTaskRecord;
    append_checklist_item(id: &str, text: &str, options: BoardMutationOptions) -> BoardTaskRecord;
    set_checklist_item_done(id: &str, checklist_item_id: &str, done: bool, options: BoardMutationOptions) -> BoardTaskRecord;
    get_limits() -> BoardWipLimits;
    set_limits(limits: BoardWipLimitsPatch, options: BoardMutationOptions) -> BoardWipLimits;
    create_plan(input: BoardPlanInput, options: BoardMutationOptions) -> Vec<BoardTaskRecord>;
    set_task_workspace(id: &str, workspace: BoardTaskWorkspace, options: BoardMutationOptions) -> BoardTaskRecord;
    heartbeat_task(id: &str, note: Option<&str>, now: Option<i64>, options: BoardMutationOptions) -> BoardTaskRecord;
    recover_stale_runs(input: RecoverStaleRunsInput) -> Vec<BoardTaskRecord>;
    assign_task(id: &str, assignee: &str, options: BoardMutationOptions) -> BoardTaskRecord;
    add_dependency(id: &str, dependency_id: &str, options: BoardMutationOptions) -> BoardTaskRecord;
    mark_ready(id: &str, options: BoardMutationOptions) -> BoardReadyResult;
    start_task(id: &str, options: BoardMutationOptions) -> BoardTaskRecord;
    start_ready_task(id: &str, options: BoardMutationOptions) -> BoardTaskRecord;
    fail_task(id: &str, error: &str, options: BoardMutationOptions) -> BoardTaskRecord;
    fail_running_run(id: &str, run_id: &str, error: &str, options: BoardMutationOptions) -> Option<BoardTaskRecord>;
    block_task(id: &str, reason: &str, options: BoardMutationOptions) -> BoardTaskRecord;
    unblock_task(id: &str, options: BoardMutationOptions) -> BoardReadyResult;
    complete_task(id: &str, summary: Option<&str>, options: BoardMutationOptions) -> BoardCompletionResult;
    complete_running_run(id: &str, run_id: &str, summary: Option<&str>, options: BoardMutationOptions) -> Option<BoardCompletionResult>;
    set_review_gate(id: &str, review: BoardReviewInput, options: BoardMutationOptions) -> BoardTaskRecord;
    approve_task(id: &str, options: BoardMutationOptions) -> BoardCompletionResult;
    reject_task(id: &str, reason: &str, options: BoardMutationOptions) -> BoardTaskRecord;
}

impl BoardService {
    pub fn new(state_dir: &str) -> Self {
        Self { store: BoardStore::new(state_dir) }
    }
}
