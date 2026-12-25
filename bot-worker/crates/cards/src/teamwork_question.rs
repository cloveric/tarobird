//! `src/core/teamwork-question.ts`: which running turns answer their questions
//! by themselves for a workflow. How they answer is in
//! `tb_protocol::teamwork_question`.
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

pub use tb_protocol::teamwork_question::*;

/// Conversation key and message id.
type Turn = (String, String);

thread_local! {
    static ACTIVE_AUTONOMOUS_TURNS: RefCell<HashMap<Turn, Rc<TeamworkAutonomousTurnContext>>> = RefCell::default();
}

/// Dropping it is what calling the returned function does in the original.
#[must_use = "the turn is registered only while this lives"]
pub struct AutonomousTurnRegistration {
    turn: Turn,
    context: Rc<TeamworkAutonomousTurnContext>,
}

impl Drop for AutonomousTurnRegistration {
    fn drop(&mut self) {
        // At the end of the thread the list may be gone before a turn.
        let _ = ACTIVE_AUTONOMOUS_TURNS.try_with(|turns| {
            // A later registration of the same turn stays.
            if turns.borrow().get(&self.turn).is_some_and(|context| Rc::ptr_eq(context, &self.context)) {
                turns.borrow_mut().remove(&self.turn);
            }
        });
    }
}

pub fn register_teamwork_autonomous_turn(conversation_key: &str, message_id: &str, context: TeamworkAutonomousTurnContext) -> AutonomousTurnRegistration {
    let registration = AutonomousTurnRegistration { turn: (conversation_key.to_owned(), message_id.to_owned()), context: Rc::new(context) };
    ACTIVE_AUTONOMOUS_TURNS.with_borrow_mut(|turns| turns.insert(registration.turn.clone(), registration.context.clone()));
    registration
}

pub fn get_teamwork_autonomous_turn(conversation_key: Option<&str>, message_id: Option<&str>) -> Option<Rc<TeamworkAutonomousTurnContext>> {
    let turn = (conversation_key?.to_owned(), message_id?.to_owned());
    if turn.0.is_empty() || turn.1.is_empty() {
        return None;
    }
    ACTIVE_AUTONOMOUS_TURNS.with_borrow(|turns| turns.get(&turn).cloned())
}
