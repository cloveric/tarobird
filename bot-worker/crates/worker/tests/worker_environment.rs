//! Runs in its own process, like the native worker.
use tb_engine_kit::env::{Env, install_worker_environment, var};
use tb_gateway::environment::load_gateway_configuration;
use tb_worker::engine_factory::build_engine_environment;

#[test]
fn settings_are_shared_with_engine_threads_without_mutating_the_process() {
    let dir = std::env::temp_dir().join(tb_js::hash::uuid());
    std::fs::create_dir(&dir).unwrap();
    let key = "SYNTHETIC_WORKER_OPTION";
    let before = std::env::var_os(key);
    std::fs::write(dir.join("bot.env"), format!("{key}=local\nTAROBOT_ALLOW_ANY_FILE_PATH=0\n")).unwrap();
    let mut base = Env::new();
    base.set("TAROBOT_ACTIVE_TURN", "stale");
    base.set("CCTB_LARK_INSTANCE", "old");
    let path = dir.to_str().unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let loaded = runtime.block_on(load_gateway_configuration(path, "synthetic", &base)).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    std::thread::spawn(move || install_worker_environment(loaded.env).unwrap()).join().unwrap();
    assert_eq!(std::env::var_os(key), before);
    assert_eq!(var(key).as_deref(), Some("local"));
    let env = Env::current();
    assert_eq!(env.get("TAROBOT_ALLOW_ANY_FILE_PATH"), Some("0"));
    assert!(!env.has("TAROBOT_ACTIVE_TURN") && !env.has("CCTB_LARK_INSTANCE"));
    let child = build_engine_environment(&env).unwrap();
    assert_eq!(child.get(key), Some("local"));
    assert_eq!(child.get("TAROBOT_INSTANCE"), Some("synthetic"));
    assert!(install_worker_environment(Env::new()).is_err());
    assert_eq!(Env::current(), env);
}
