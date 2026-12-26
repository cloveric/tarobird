//! `tests/deepseek-default-model-shared-read.test.ts`
use std::cell::RefCell;
use std::rc::Rc;

use async_trait::async_trait;
use tb_js::{AbortController, AbortSignal, Deferred, Res, Value, bail, json};

use super::super::{DeepSeekHarnessAdapter, DeepSeekHarnessAdapterOptions, DeepSeekHarnessGateway};
use crate::deepseek_harness_protocol::{ProtocolHandlers, Receipt, ReplyError};
use crate::testing::run;

/// Answers a read when told to, or fails it when its caller is stopped.
#[derive(Default)]
struct Gateway(RefCell<Vec<Deferred<Value>>>);

#[async_trait(?Send)]
impl DeepSeekHarnessGateway for Gateway {
    async fn connect(&self, _: ProtocolHandlers) -> Res {
        Ok(())
    }
    async fn request(&self, method: &str, _: Value, signal: Option<&AbortSignal>) -> Res<Value> {
        if method != "settings.describe" {
            bail!("unexpected {method}");
        }
        let answer = Deferred::new();
        self.0.borrow_mut().push(answer.clone());
        let signal = signal.expect("the caller's signal");
        signal.race(answer.promise()).await
    }
    async fn respond(&self, _: &str, _: Value) -> Res<Receipt> {
        bail!("unexpected answer")
    }
    async fn respond_error(&self, _: &str, _: &ReplyError) -> Res<Receipt> {
        bail!("unexpected answer")
    }
    async fn close(&self) -> Res {
        Ok(())
    }
}

/// Sessions of one Bot share one read of DeepSeek's default model. A stop in
/// the session that began the read must not fail another session waiting on it.
#[test]
fn a_stop_in_one_session_does_not_fail_another_ones_wait() {
    run(async {
        let gateway = Rc::new(Gateway::default());
        let adapter = DeepSeekHarnessAdapter::new(DeepSeekHarnessAdapterOptions::new(gateway.clone(), "/workspace")).0;
        let (first, second) = (AbortController::new(), AbortController::new());
        let (first_signal, second_signal) = (first.signal(), second.signal());
        let stopped = adapter.load_host_default_model(Some(&first_signal), false);
        let waiting = adapter.load_host_default_model(Some(&second_signal), false);
        let user = async {
            tb_js::next_turn().await;
            assert_eq!(gateway.0.borrow().len(), 1, "one read for both");
            first.abort();
            while gateway.0.borrow().len() < 2 {
                tb_js::next_turn().await;
            }
            let again = gateway.0.borrow()[1].clone();
            again.resolve(json!({ "namespaces": [{ "ns": "agent-default-model", "value": { "provider": "alpha", "model": "family/model" } }] }));
        };
        let (stopped, waiting, ()) = tokio::join!(stopped, waiting, user);
        assert_eq!(stopped.unwrap_err().name(), "AbortError");
        assert_eq!(waiting.unwrap().provider.as_deref(), Some("alpha"));
    });
}

#[test]
fn client_zone_uses_worker_tz_but_not_the_cron_override() {
    use tb_engine_kit::env::{Env, install_worker_environment};

    // Installing a worker environment is process-wide and irreversible.
    const CHILD: &str = "TB_TEST_DEEPSEEK_ZONE";
    if std::env::var_os(CHILD).is_none() {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child.args(["--exact", "deepseek_harness_adapter::tests::default_model::client_zone_uses_worker_tz_but_not_the_cron_override", "--nocapture"]);
        assert!(child.env(CHILD, "1").env_remove("TZ").env("CCTB_TIMEZONE", "Asia/Tokyo").status().unwrap().success());
        return;
    }

    let mut env = Env::current();
    env.set("TZ", "Pacific/Honolulu");
    install_worker_environment(env).unwrap();
    assert_eq!(tb_state::cron_timezone::resolve_default_cron_timezone(), "Asia/Tokyo");
    let mut options = DeepSeekHarnessAdapterOptions::new(Rc::new(Gateway::default()), "/workspace");
    assert_eq!(DeepSeekHarnessAdapter::new(options.clone()).0.client_time_zone, "Pacific/Honolulu");
    options.client_time_zone = Some("Europe/London".into());
    assert_eq!(DeepSeekHarnessAdapter::new(options).0.client_time_zone, "Europe/London");
}
