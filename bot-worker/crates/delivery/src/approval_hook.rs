//! `requestCoreApproval` of `src/core/card-actions.ts`: the interactive
//! question card. `tb-core` provides it and builds on this crate, so it
//! installs the function at start-up. The types are the ones `tb-core` uses.
use std::cell::RefCell;

use tb_core_api::{ApprovalInput, RequestApproval};
use tb_engine_api::ApprovalDecision;
use tb_js::{Res, bail};

thread_local! {
    static REQUEST: RefCell<Option<RequestApproval>> = const { RefCell::new(None) };
}

/// Called once by the program (and by tests) before any engine runs.
pub fn set_request_core_approval(request: Option<RequestApproval>) {
    REQUEST.set(request);
}

pub async fn request_core_approval(input: ApprovalInput) -> Res<ApprovalDecision> {
    let request = REQUEST.with_borrow(Clone::clone);
    match request {
        Some(request) => request(input).await,
        None => bail!("The question cards of the message core are not installed"),
    }
}
