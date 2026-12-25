//! `src/runtime/speed-settings.ts` is `speed_settings` of `tb-config`. It asks
//! the engine program, which it finds with the worker's model sources and the
//! session of the running turn, so the program connects it once at start.
use std::cell::RefCell;
use std::rc::Rc;

use tb_engine_api::Engine;
use tb_js::promise::LocalFuture;
use tb_js::{JsError, Res, Value};

/// `speedSettings(stateDir, engine, 0)`: `{ ok: true, settings }` or
/// `{ ok: false, error }`.
pub type ReadSpeedSettings = Rc<dyn Fn(String, Engine) -> LocalFuture<'static, Res<Value>>>;

thread_local!(static READ: RefCell<Option<ReadSpeedSettings>> = const { RefCell::new(None) });

pub fn connect(read: ReadSpeedSettings) {
    READ.set(Some(read));
}

pub(crate) async fn speed_settings(state_dir: &str, engine: Engine) -> Res<Value> {
    let read = READ.with_borrow(Clone::clone).ok_or_else(|| JsError::new("The speed settings are not connected"))?;
    read(state_dir.to_owned(), engine).await
}
