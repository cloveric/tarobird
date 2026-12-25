//! The turn that a piece of work belongs to.
use std::cell::RefCell;
use std::rc::Rc;

use tb_js::{AsyncLocal, Value};

/// The original's `context` store. Values come from validated Hub frames.
#[derive(Default)]
pub struct TurnScope {
    pub conversation_id: String,
    pub message_id: Option<String>,
    pub workbench: Option<Value>,
    pub workbench_context_omitted: Option<Value>,
    pub queue_slot: bool,
    pub canvas_connected: bool,
    /// Never an empty list.
    pub connected_plugins: Option<Value>,
    pub ticket: Option<Value>,
    pub bot_source: Option<Value>,
    pub teamwork_handoff: bool,
    pub ticket_notice: bool,
    pub group_discussion: Option<Value>,
    pub group_session: Option<Value>,
    pub group_task_binding: RefCell<Option<Value>>,
    pub(super) admit: Option<Rc<dyn Fn()>>,
    pub(super) turn_config_ready: Option<Rc<dyn Fn()>>,
    pub(super) turn_outcome: RefCell<Option<Value>>,
}

pub(super) static TURN: AsyncLocal<TurnScope> = AsyncLocal::new();

impl TurnScope {
    pub(crate) fn current() -> Option<Rc<Self>> {
        TURN.get()
    }

    /// A turn that the owner of the conversation started here, whose input the
    /// App tools may act on.
    pub(super) fn is_user_turn(&self) -> bool {
        self.message_id.is_some() && self.bot_source.is_none() && self.group_discussion.is_none()
    }
}
