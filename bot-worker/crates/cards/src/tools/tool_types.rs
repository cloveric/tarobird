//! `src/tools/tool-types.ts`
use std::rc::Rc;

use tb_config::instance_config::load_instance_config;
use tb_core_api::Scheduler;
use tb_engine_api::Locale;
use tb_js::{JsError, Map, Res, Value};
use tb_state::cron_store::CronStore;
use tb_state::timeline_log::{TimelineChannel, TimelineEvent, TimelineEventType};

/// The conversation a tool acts for.
#[derive(Clone)]
pub struct CoreToolContext {
    /// `cronRuntime.scheduler`; `None`: reminders are not running.
    pub scheduler: Option<Rc<dyn Scheduler>>,
    pub state_dir: String,
    pub chat_id: i64,
    pub user_id: i64,
    pub chat_type: Option<String>,
    pub message_thread_id: Option<i64>,
    pub conversation_key: Option<String>,
    pub lark_chat_id: Option<String>,
    pub lark_thread_id: Option<String>,
    pub lark_message_id: Option<String>,
    pub locale: Locale,
    pub instance_name: Option<String>,
    pub update_id: Option<i64>,
}

/// `CoreToolCronRuntime`
pub(crate) struct CronRuntime {
    pub store: CronStore,
    pub scheduler: Rc<dyn Scheduler>,
}

impl CoreToolContext {
    /// The jobs of this Bot, with its time zone as the default. Every store of
    /// the same file takes turns through the lock beside it, so a tool opens
    /// its own as `/cron` does.
    pub(crate) async fn cron_runtime(&self) -> Res<CronRuntime> {
        let scheduler = self.scheduler.clone().ok_or_else(|| JsError::new("cron subsystem is not running"))?;
        let config = load_instance_config(&self.state_dir).await;
        Ok(CronRuntime { store: CronStore::new(&self.state_dir, Some(&config.timezone)), scheduler })
    }

    pub(crate) fn timeline_event(&self, kind: TimelineEventType, outcome: &str, detail: Option<&str>, metadata: Value) -> TimelineEvent {
        TimelineEvent {
            instance_name: self.instance_name.clone(),
            channel: Some(TimelineChannel::Gateway),
            chat_id: Some(self.chat_id),
            user_id: Some(self.user_id),
            update_id: self.update_id,
            outcome: Some(outcome.to_owned()),
            detail: detail.map(str::to_owned),
            metadata: match metadata {
                Value::Object(map) => Some(map),
                _ => Some(Map::new()),
            },
            ..TimelineEvent::new(kind)
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CoreToolResult {
    pub ok: bool,
    pub message: String,
    pub error: Option<String>,
    pub metadata: Option<Value>,
}

impl CoreToolResult {
    pub(crate) fn accepted(message: String, metadata: Option<Value>) -> Self {
        Self { ok: true, message, error: None, metadata }
    }

    pub(crate) fn rejected(message: String, error: impl Into<String>) -> Self {
        Self { ok: false, message, error: Some(error.into()), metadata: None }
    }

    /// `accepted` or `rejected`. The third one, `partial`, belongs to the tools
    /// that send files.
    pub fn status(&self) -> &'static str {
        if self.ok { "accepted" } else { "rejected" }
    }
}
