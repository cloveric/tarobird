//! Ending a process tree. Tests must never signal a process of this computer,
//! so there the call is only recorded.
pub use tb_engine_kit::KillOptions;
use tb_engine_kit::engine_children::EngineChildren;
#[cfg(not(test))]
pub use tb_engine_kit::{kill_process_tree, kill_process_tree as kill_side_tree};

/// The commands of the Claude process `pid`. A test's number may belong to a
/// real process, so there nothing is noted.
pub fn engine_children(pid: Option<u32>) -> EngineChildren {
    EngineChildren::new(pid.filter(|_| !cfg!(test)))
}

#[cfg(test)]
pub use stand_in::*;

#[cfg(test)]
mod stand_in {
    use std::cell::RefCell;
    use std::rc::Rc;

    use tb_js::Promise;

    use super::KillOptions;

    type Hook = Rc<dyn Fn(Option<u64>) -> Promise<()>>;
    thread_local!(static HOOK: RefCell<Option<Hook>> = const { RefCell::new(None) });

    /// Receives the grace of every kill and says when the tree has ended.
    pub fn on_kill(hook: impl Fn(Option<u64>) -> Promise<()> + 'static) {
        HOOK.with(|slot| *slot.borrow_mut() = Some(Rc::new(hook)));
    }

    /// Side questions and isolated answers end their own process.
    pub fn kill_side_tree(_pid: Option<u32>, _options: KillOptions) -> Promise<()> {
        Promise::resolved(())
    }

    pub fn kill_process_tree(_pid: Option<u32>, options: KillOptions) -> Promise<()> {
        let hook = HOOK.with(|slot| slot.borrow().clone());
        hook.map_or_else(|| Promise::resolved(()), |hook| hook(options.grace_ms))
    }
}
