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
    let before_tz = std::env::var_os("TZ");
    let settings = format!("{key}=local\nTAROBOT_ALLOW_ANY_FILE_PATH=0\nTZ=Pacific/Honolulu\nCCTB_TIMEZONE=Asia/Tokyo\n");
    std::fs::write(dir.join("bot.env"), settings).unwrap();
    let mut base = Env::new();
    base.set("TAROBOT_ACTIVE_TURN", "stale");
    base.set("CCTB_LARK_INSTANCE", "old");
    let path = dir.to_str().unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let loaded = runtime.block_on(load_gateway_configuration(path, "synthetic", &base)).unwrap();
    base.set("TZ", "Europe/London");
    let inherited = runtime.block_on(load_gateway_configuration(path, "synthetic", &base)).unwrap();
    assert_eq!(inherited.env.get("TZ"), Some("Europe/London"));
    std::fs::remove_dir_all(&dir).unwrap();
    std::thread::spawn(move || install_worker_environment(loaded.env).unwrap()).join().unwrap();
    assert_eq!(std::env::var_os(key), before);
    assert_eq!(var(key).as_deref(), Some("local"));
    let env = Env::current();
    assert_eq!(env.get("TAROBOT_ALLOW_ANY_FILE_PATH"), Some("0"));
    assert!(!env.has("TAROBOT_ACTIVE_TURN") && !env.has("CCTB_LARK_INSTANCE"));
    assert_eq!(std::env::var_os("TZ"), before_tz);
    assert_eq!(env.get("TZ"), Some("Pacific/Honolulu"));
    assert!(!env.has("CCTB_TIMEZONE"));
    assert_eq!(tb_state::cron_timezone::resolve_default_cron_timezone(), "Pacific/Honolulu");
    assert_eq!(tb_config::instance_config::InstanceConfig::default().timezone, "Pacific/Honolulu");
    assert_eq!(tb_state::cron_timezone::format_in_cron_timezone("2026-06-01T05:00:00.000Z", None), "2026-05-31 19:00 (Pacific/Honolulu)");
    let child = build_engine_environment(&env).unwrap();
    assert_eq!(child.get(key), Some("local"));
    assert_eq!(child.get("TAROBOT_INSTANCE"), Some("synthetic"));
    assert!(install_worker_environment(Env::new()).is_err());
    assert_eq!(Env::current(), env);
}
