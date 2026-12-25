//! What the user learns while the turn waits for the session lock or for a
//! free engine worker.
use std::rc::Rc;

use tb_js::promise::LocalFuture;
use tb_js::{Res, obj};
use tb_locale::core_locale::render_core_turn_pool_wait;
use tb_locale::host_t;
use tb_media::turn_lock::{BridgeTurnLockWaitEvent, OnTurnLockWait};
use tb_media::turn_pool::{OnPoolWait, TurnPoolWaitEvent};
use tb_state::timeline_log::TimelineEventType;

use super::Entry;
use super::engine_turn::EngineTurn;
use tb_delivery::delivery::{deliver_core_response, reply_to_message, send_core_markdown};

impl EngineTurn {
    /// `handleTurnLockAcquired`
    pub(super) fn on_turn_lock_acquired(self: &Rc<Self>) -> Rc<dyn Fn(i64) -> LocalFuture<'static, Res>> {
        let this = self.clone();
        Rc::new(move |waited_ms| {
            let this = this.clone();
            Box::pin(async move {
                // Only waits worth explaining; most turns get the lock at once.
                if waited_ms >= 1_000 {
                    let entry = Entry::default().detail("engine.lock.acquired").metadata(obj! { "waitedMs": waited_ms });
                    this.turn.timeline(TimelineEventType::EngineEvent, entry).await;
                }
                Ok(())
            })
        })
    }

    /// `handleTurnLockWait`
    pub(super) fn on_turn_lock_wait(self: &Rc<Self>) -> OnTurnLockWait {
        let this = self.clone();
        Rc::new(move |event| {
            let this = this.clone();
            Box::pin(async move {
                this.explain_lock_wait(event).await;
                Ok(())
            })
        })
    }

    async fn explain_lock_wait(&self, event: BridgeTurnLockWaitEvent) {
        let entry = Entry::default().detail("waiting for shared engine session lock").metadata(obj! {
            "sessionId": event.session_id, "waitedMs": event.waited_ms, "reason": event.reason.as_str()
        });
        self.turn.timeline(TimelineEventType::EngineLockWaiting, entry).await;
        let text = host_t!(self.turn.locale, "另一个入口正在使用同一个 AI session，这条消息已排队等待。前一个任务完成后会继续处理。");
        let delivery = self.response_delivery(text, Some(self.turn.normalized.message_id.clone()));
        if let Err(error) = deliver_core_response(delivery).await {
            self.delivery_failed(&error, obj! { "eventType": "engine.lock.waiting" }).await;
        }
    }

    /// `handleTurnPoolWait`
    pub(super) fn on_turn_pool_wait(self: &Rc<Self>) -> OnPoolWait {
        let this = self.clone();
        Rc::new(move |event| {
            let this = this.clone();
            Box::pin(async move {
                this.explain_pool_wait(event).await;
                Ok(())
            })
        })
    }

    async fn explain_pool_wait(&self, event: TurnPoolWaitEvent) {
        let entry = Entry::default().detail("waiting for shared AI worker capacity").metadata(obj! {
            "waitedMs": event.waited_ms, "activeCount": event.active_count, "maxActive": event.max_active, "reason": TurnPoolWaitEvent::REASON
        });
        self.turn.timeline(TimelineEventType::EngineLockWaiting, entry).await;
        let normalized = &self.turn.normalized;
        let text = render_core_turn_pool_wait(self.turn.locale);
        if let Err(error) = send_core_markdown(&self.turn.input.channel, &normalized.chat_id, &text, reply_to_message(normalized)).await {
            self.delivery_failed(&error, obj! { "eventType": "engine.lock.waiting", "phase": "turn-pool" }).await;
        }
    }
}
