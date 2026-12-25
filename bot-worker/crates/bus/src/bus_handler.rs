//! `src/bus/bus-handler.ts`: runs a task from another Bot as a turn of this
//! one.
use std::cell::Cell;
use std::rc::Rc;

use tb_config::instance_config::load_instance_config;
use tb_core_api::{Bridge, BusTalkResponse, TurnInput};
use tb_engine_api::Locale;
use tb_engine_kit::error_classification::{classify_failure, get_bus_error_semantics};
use tb_js::promise::LocalFuture;
use tb_js::string::{len16, to_fixed};
use tb_js::{AbortSignal, JsError, Map, Res, Value, hash, obj, time};
use tb_state::audit_events::append_audit_event_best_effort;
use tb_state::audit_log::AuditEvent;
use tb_state::timeline_log::{TimelineChannel, TimelineEvent, TimelineEventType};

use crate::bus_protocol::{BusErrorResponseInput, BusTalkRequest, create_bus_error_response, create_bus_talk_response_envelope};
use tb_runtime::bridge_turn::{check_budget_availability, record_bridge_turn_usage};
use tb_runtime::timeline_events::append_timeline_event_best_effort;

/// The signal is local execution context, never accepted from the wire request
/// body. It aborts when the caller is gone.
pub type BusTalkHandler = Rc<dyn Fn(BusTalkRequest, AbortSignal) -> LocalFuture<'static, Res<BusTalkResponse>>>;

struct BusTurn {
    bridge: Bridge,
    state_dir: String,
    instance_name: String,
    request: BusTalkRequest,
    signal: AbortSignal,
    chat_id: i64,
    started_at: i64,
}

impl BusTurn {
    fn duration_ms(&self) -> i64 {
        time::now_ms() - self.started_at
    }

    /// `{ fromInstance, depth, ...more }`
    fn metadata(&self, more: Value) -> Option<Map<String, Value>> {
        let mut metadata = Map::new();
        metadata.insert("fromInstance".into(), self.request.from_instance.as_str().into());
        metadata.insert("depth".into(), self.request.depth.into());
        if let Value::Object(more) = more {
            metadata.extend(more);
        }
        Some(metadata)
    }

    async fn timeline(&self, kind: TimelineEventType, outcome: Option<&str>, detail: Option<&str>, metadata: Value) {
        let event = TimelineEvent {
            instance_name: Some(self.instance_name.clone()),
            channel: Some(TimelineChannel::Bus),
            chat_id: Some(self.chat_id),
            user_id: Some(0),
            outcome: outcome.map(str::to_owned),
            detail: detail.map(str::to_owned),
            metadata: self.metadata(metadata),
            ..TimelineEvent::new(kind)
        };
        append_timeline_event_best_effort(&self.state_dir, event, "bus timeline event").await;
    }

    async fn audit(&self, kind: &str, outcome: &str, detail: Option<&str>, metadata: Value) {
        let event = AuditEvent {
            kind: kind.to_owned(),
            instance_name: Some(self.instance_name.clone()),
            outcome: Some(outcome.to_owned()),
            detail: detail.map(str::to_owned),
            metadata: self.metadata(metadata),
            ..AuditEvent::default()
        };
        append_audit_event_best_effort(&self.state_dir, event, "bus audit event").await;
    }

    fn failure(&self, error: &str, error_code: &str, retryable: bool) -> BusTalkResponse {
        create_bus_error_response(BusErrorResponseInput {
            from_instance: Some(self.instance_name.clone()),
            error: error.to_owned(),
            error_code: error_code.to_owned(),
            retryable,
            duration_ms: Some(self.duration_ms() as f64),
        })
    }

    async fn run(self) -> Res<BusTalkResponse> {
        self.timeline(TimelineEventType::TurnStarted, None, None, Value::Null).await;
        let config = load_instance_config(&self.state_dir).await;
        let budget_usd = config.budget_usd;
        if let Some(exhausted) = check_budget_availability(&self.state_dir, budget_usd, Locale::En).await? {
            self.audit("bus.reply", "reply", Some("budget exhausted"), obj! { "durationMs": self.duration_ms() }).await;
            let metadata = obj! { "budgetUsd": exhausted.budget_usd, "totalCostUsd": exhausted.usage.totals.total_cost_usd };
            self.timeline(TimelineEventType::BudgetBlocked, None, Some("budget exhausted"), metadata).await;
            return Ok(self.failure(&exhausted.message, "budget_exhausted", false));
        }
        match self.answer(budget_usd, config.disable_runtime_timeout == Some(true)).await {
            Ok(response) => Ok(response),
            Err(error) => Ok(self.fail(&error).await),
        }
    }

    async fn answer(&self, budget_usd: Option<f64>, disable_runtime_timeout: bool) -> Res<BusTalkResponse> {
        self.signal.throw_if_aborted()?;
        let turn = TurnInput {
            chat_id: self.chat_id,
            user_id: 0,
            chat_type: "bus".to_owned(),
            text: self.request.prompt.clone(),
            // A neutral logical ID starts a fresh, unbound session on every engine.
            session_id_override: Some(format!("tarobot-bus-{}", hash::uuid())),
            disable_runtime_timeout,
            abort_signal: Some(self.signal.clone()),
            ..TurnInput::default()
        };
        let result = self.bridge.handle_authorized_message(turn).await?.response;

        let recorded = record_bridge_turn_usage(&self.state_dir, result.usage.as_ref(), budget_usd).await?;
        // Preserve reported usage even if cancellation races a completed turn,
        // but never label a cancelled request as a successful delivery.
        self.signal.throw_if_aborted()?;
        let response_chars = len16(&result.text);
        self.audit("bus.handle", "success", None, obj! { "durationMs": self.duration_ms(), "responseChars": response_chars }).await;
        if let (true, Some(budget_usd)) = (recorded.reached_budget, budget_usd) {
            let spent = recorded.usage.totals.total_cost_usd;
            let detail = format!("budget threshold reached: ${} / ${}", to_fixed(spent, 4), to_fixed(budget_usd, 2));
            self.audit("bus.reply", "reply", Some(&detail), obj! { "durationMs": self.duration_ms() }).await;
            let metadata = obj! { "totalCostUsd": spent, "budgetUsd": budget_usd };
            self.timeline(TimelineEventType::BudgetThresholdReached, None, Some(&detail), metadata).await;
        }
        let metadata = obj! { "responseChars": response_chars, "durationMs": self.duration_ms() };
        self.timeline(TimelineEventType::TurnCompleted, Some("success"), None, metadata).await;
        Ok(create_bus_talk_response_envelope(BusTalkResponse {
            success: true,
            text: result.text,
            from_instance: Some(self.instance_name.clone()),
            duration_ms: Some(self.duration_ms() as f64),
            ..BusTalkResponse::default()
        }))
    }

    async fn fail(&self, error: &JsError) -> BusTalkResponse {
        let cancelled = self.signal.is_aborted();
        let category = classify_failure(error);
        let mapped = get_bus_error_semantics(category);
        let detail = Some(error.message());
        let metadata = obj! {
            "durationMs": self.duration_ms(), "failureCategory": category.as_str(), "cancelled" ?: cancelled.then_some(true),
        };
        self.audit("bus.handle", "error", detail, metadata).await;
        let metadata = obj! { "durationMs": self.duration_ms(), "failureCategory": category.as_str() };
        let outcome = if cancelled { "interrupted" } else { "error" };
        self.timeline(TimelineEventType::TurnCompleted, Some(outcome), detail, metadata).await;
        let (code, retryable) = if cancelled { ("cancelled", false) } else { (mapped.code, mapped.retryable) };
        self.failure(error.message(), code, retryable)
    }
}

/// Only `handle_authorized_message` of `bridge` is ever called.
pub fn create_bus_talk_handler(bridge: Bridge, state_dir: &str, instance_name: &str) -> BusTalkHandler {
    // Process-local synthetic chat IDs for bus turns, used only for timeline/audit
    // labelling. They must NOT key a persisted session: a per-process counter would
    // reset to -1 on restart and resume an unrelated previous bus session (context
    // bleed) while accumulating stored sessions without bound. Each bus turn instead
    // runs on a fresh ephemeral session via session_id_override (never
    // persisted/resumed), minted as a logical `tarobot-bus-<uuid>` id.
    let counter = Cell::new(0_i64);
    let (state_dir, instance_name) = (state_dir.to_owned(), instance_name.to_owned());
    Rc::new(move |request, signal| {
        counter.set(counter.get() + 1);
        let turn = BusTurn {
            bridge: bridge.clone(),
            state_dir: state_dir.clone(),
            instance_name: instance_name.clone(),
            request,
            signal,
            chat_id: -counter.get(),
            started_at: time::now_ms(),
        };
        Box::pin(turn.run())
    })
}
