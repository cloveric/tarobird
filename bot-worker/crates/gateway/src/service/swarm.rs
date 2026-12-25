//! Whether the installed Antigravity program offers `/swarm`.
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use tb_config::antigravity_acp_support::{antigravity_supports_swarm, resolve_antigravity_executable};
use tb_engine_kit::env::Env;
use tb_js::{Promise, time};

const NEGATIVE_TTL_MS: i64 = 60_000;
const COMMANDS_RACE_MS: u64 = 250;

/// `buildEngineEnvironment(process.env, "gateway")`
pub type EngineEnvironment = Rc<dyn Fn() -> Env>;

struct Probe {
    executable: String,
    supported: Promise<bool>,
    /// When a "no" is asked again.
    expires_at: Rc<Cell<Option<i64>>>,
}

pub(super) struct SwarmSupport {
    environment: EngineEnvironment,
    probe: RefCell<Option<Probe>>,
}

impl SwarmSupport {
    pub(super) fn new(environment: EngineEnvironment) -> Self {
        Self { environment, probe: RefCell::default() }
    }

    pub(super) fn start(&self) -> Promise<bool> {
        let env = (self.environment)();
        let executable = resolve_antigravity_executable(&env);
        if let Some(probe) = &*self.probe.borrow()
            && probe.executable == executable
            && probe.expires_at.get().is_none_or(|expires_at| expires_at > time::now_ms())
        {
            return probe.supported.clone();
        }
        let expires_at = Rc::new(Cell::new(None));
        let supported = Promise::start({
            let (executable, expires_at) = (executable.clone(), expires_at.clone());
            async move {
                let supported = antigravity_supports_swarm(&executable, &env).await;
                if !supported {
                    expires_at.set(Some(time::now_ms() + NEGATIVE_TTL_MS));
                }
                Ok(supported)
            }
        });
        *self.probe.borrow_mut() = Some(Probe { executable, supported: supported.clone(), expires_at });
        supported
    }

    /// The answer, or "no" while the program takes too long to give one.
    pub(super) async fn known(&self) -> bool {
        let probe = self.start();
        if let Some(settled) = probe.peek() {
            return settled.unwrap_or(false);
        }
        tokio::time::timeout(Duration::from_millis(COMMANDS_RACE_MS), probe).await.is_ok_and(|supported| supported.unwrap_or(false))
    }
}
