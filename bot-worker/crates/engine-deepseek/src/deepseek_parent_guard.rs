//! `src/codex/deepseek-parent-guard.ts`
//!
//! DSH web ignores stdin EOF. A private preload keeps its writer lock from
//! outliving the bridge after SIGKILL. Only this child receives the marker;
//! remove it before DSH starts so spawned tools cannot inherit the watchdog.
use tb_engine_kit::Env;
use tb_js::string::encode_uri_component;

const PRELOAD: &str = "
const parent = Number(process.env.TAROCUB_DSH_PARENT_PID);
delete process.env.TAROCUB_DSH_PARENT_PID;
if (Number.isSafeInteger(parent) && parent > 1) {
  const initialParent = process.ppid;
  const watch = setInterval(() => {
    let alive = true;
    try { process.kill(parent, 0); } catch (error) { alive = error.code !== 'ESRCH'; }
    if (alive && (process.platform === 'win32' || process.ppid === initialParent)) return;
    clearInterval(watch);
    setTimeout(() => process.kill(process.pid, 'SIGKILL'), 1000);
    process.kill(process.pid, 'SIGTERM');
  }, 100);
  watch.unref();
}
";

pub fn deepseek_parent_guard_environment(env: &Env) -> Env {
    let preload = format!("--import=data:text/javascript,{}", encode_uri_component(PRELOAD));
    let options = match env.get("NODE_OPTIONS").filter(|options| !options.is_empty()) {
        Some(options) => format!("{options} {preload}"),
        None => preload,
    };
    let mut guarded = env.clone();
    guarded.set("NODE_OPTIONS", options);
    guarded.set("TAROCUB_DSH_PARENT_PID", std::process::id().to_string());
    guarded
}
