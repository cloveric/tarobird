//! Optional metrics. They must never break a user turn.
use std::rc::Rc;

use async_trait::async_trait;
use tb_js::string::trim;
use tb_js::{JsError, Map, Res, Value, warn};

use tb_engine_kit::env::Env;

/// Values are strings, numbers or booleans.
pub type TelemetryTags = Map<String, Value>;

#[derive(Clone, Debug, PartialEq)]
pub struct TelemetryEvent {
    pub kind: String,
    pub value: Option<Value>,
    pub tags: Option<TelemetryTags>,
    pub timestamp: Option<String>,
}

#[async_trait(?Send)]
pub trait TelemetryAdapter {
    async fn emit(&self, _event: TelemetryEvent) -> Res {
        Ok(())
    }
    async fn record_metric(&self, _name: &str, _value: f64, _tags: TelemetryTags) -> Res {
        Ok(())
    }
    async fn record_error(&self, _error: &JsError, _tags: TelemetryTags) -> Res {
        Ok(())
    }
    async fn flush(&self) -> Res {
        Ok(())
    }
    async fn close(&self) -> Res {
        Ok(())
    }
}

pub struct NoopTelemetryAdapter;

#[async_trait(?Send)]
impl TelemetryAdapter for NoopTelemetryAdapter {}

/// `wrapSafeTelemetryAdapter`: every call succeeds.
pub struct SafeTelemetryAdapter(pub Rc<dyn TelemetryAdapter>);

#[async_trait(?Send)]
impl TelemetryAdapter for SafeTelemetryAdapter {
    async fn emit(&self, event: TelemetryEvent) -> Res {
        let _ = self.0.emit(event).await;
        Ok(())
    }
    async fn record_metric(&self, name: &str, value: f64, tags: TelemetryTags) -> Res {
        let _ = self.0.record_metric(name, value, tags).await;
        Ok(())
    }
    async fn record_error(&self, error: &JsError, tags: TelemetryTags) -> Res {
        let _ = self.0.record_error(error, tags).await;
        Ok(())
    }
    async fn flush(&self) -> Res {
        let _ = self.0.flush().await;
        Ok(())
    }
    async fn close(&self) -> Res {
        let _ = self.0.close().await;
        Ok(())
    }
}

/// Whether the variables name a JavaScript module, which this program cannot
/// load. The worker then leaves the Bot to the Node background.
pub fn names_telemetry_module(env: &Env) -> bool {
    let module = env.get("TAROCUB_TELEMETRY_MODULE").or_else(|| env.get("LARK_CHANNEL_TELEMETRY_MODULE")).map(trim);
    module.is_some_and(|module| !module.is_empty())
}

/// Without a module there are no metrics. With one it behaves like the original
/// when that module fails to load: it says so once and goes on.
pub fn load_telemetry_adapter_from_env(env: &Env) -> Rc<dyn TelemetryAdapter> {
    if names_telemetry_module(env) {
        warn!("Failed to load telemetry adapter: the native Bot background cannot run a JavaScript module");
    }
    Rc::new(NoopTelemetryAdapter)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failing_adapter_never_breaks_a_turn() {
        struct Broken;
        #[async_trait(?Send)]
        impl TelemetryAdapter for Broken {
            async fn record_metric(&self, _name: &str, _value: f64, _tags: TelemetryTags) -> Res {
                Err(JsError::new("broken"))
            }
        }
        crate::testing::local(async {
            assert!(Broken.record_metric("run_e2e_ms", 1.0, Map::new()).await.is_err());
            SafeTelemetryAdapter(Rc::new(Broken)).record_metric("run_e2e_ms", 1.0, Map::new()).await.unwrap();
            let named: Env = [("TAROCUB_TELEMETRY_MODULE", "file:///does/not/exist.mjs")].into_iter().collect();
            for env in [Env::new(), named] {
                load_telemetry_adapter_from_env(&env).record_metric("run_e2e_ms", 1.0, Map::new()).await.unwrap();
            }
        });
    }
}
