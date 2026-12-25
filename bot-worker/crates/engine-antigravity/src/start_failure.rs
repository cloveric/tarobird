//! Why `agy` did not start.
use tb_engine_kit::ChildProcess;
use tb_js::JsError;

/// Node tells that a program could not be started before anything written to
/// it fails. Here the write fails at once: whoever hears of it asks for the
/// reason behind it.
pub(crate) async fn start_failure_or(child: &ChildProcess, error: JsError) -> JsError {
    if child.pid().is_some() { error } else { child.exited().await.err().unwrap_or(error) }
}
