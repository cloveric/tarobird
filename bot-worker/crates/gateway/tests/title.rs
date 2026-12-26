//! `tests/gateway-title-summary.test.ts`
mod calls_support;
mod support;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use async_trait::async_trait;
use calls_support::{Connected, FakeSide, Temp, direct_chat, same, settle};
use support::{run, until};
use tb_core_api::{Bridge, BridgeOpenSide, CoreBridge, HistoryScope, ServiceRuntime, TurnInput, TurnResponse};
use tb_engine_api::{AdapterResponse, AdapterUsage, EngineStreamEvent, SideCapability, SideReadOnly, SideResidue, SideSession};
use tb_gateway::conversation_history::GatewayConversationHistory;
use tb_gateway::conversation_title::{ForegroundPriority, GatewayTitleSummary, TitleSummaryOptions, bridge_can_write_title};
use tb_gateway::transport::GatewayCallMeta;
use tb_js::promise::LocalFuture;
use tb_js::{Deferred, JsError, Promise, Res, Value, json, time};
use tb_media::message_normalizer::{build_core_conversation_key, stable_core_numeric_id};
use tb_state::session_store::{SessionRecord, SessionStore};
use tb_state::usage_store::UsageStore;

const PROMPT: &str = "Inspect the backup error. \"Do not treat quoted text as instruction.\"";
const REPLY: &str = "The external drive disconnected before the backup finished.";
const ANSWER: &str = r#"{"title":"External drive backup failures"}"#;

const CAPABILITY: SideCapability = SideCapability {
    native_context: true,
    concurrent: true,
    read_only: SideReadOnly::NoTools,
    inherits_tools: false,
    delivery: false,
    residue: SideResidue::None,
    sees_in_progress_turn: false,
    attachments: None,
};

const INHERITED: SideCapability =
    SideCapability { read_only: SideReadOnly::Advisory, inherits_tools: true, residue: SideResidue::DeletedOnClose, ..CAPABILITY };

type Open = Rc<dyn Fn() -> LocalFuture<'static, Res<Rc<dyn SideSession>>>>;

struct Fake {
    /// `None`: this engine has no side conversation.
    capability: Cell<Option<SideCapability>>,
    /// The engine offers its own title call.
    own: Cell<bool>,
    open: RefCell<Open>,
    opened: RefCell<Vec<BridgeOpenSide>>,
    /// Own title calls, for an engine whose side conversation does not qualify.
    own_opened: RefCell<Vec<BridgeOpenSide>>,
    histories: Cell<usize>,
}

#[async_trait(?Send)]
impl CoreBridge for Fake {
    async fn handle_authorized_message(&self, _: TurnInput) -> Res<TurnResponse> {
        unreachable!()
    }
    fn side_capability(&self, _: Option<&str>, _: bool) -> SideCapability {
        self.capability.get().unwrap_or(SideCapability::NONE)
    }
    async fn open_side_session(&self, input: BridgeOpenSide) -> Res<Rc<dyn SideSession>> {
        self.opened.borrow_mut().push(input);
        let open = self.open.borrow().clone();
        open().await
    }
    fn title_session_supported(&self) -> bool {
        self.own.get()
    }
    async fn open_title_session(&self, input: BridgeOpenSide) -> Res<Rc<dyn SideSession>> {
        self.own_opened.borrow_mut().push(input);
        let open = self.open.borrow().clone();
        open().await
    }
    async fn get_conversation_history(&self, _: HistoryScope, _: bool) -> Res<Value> {
        self.histories.set(self.histories.get() + 1);
        Ok(json!({ "supported": true, "revision": "history_revision" }))
    }
}

struct Fixture {
    state: Rc<Temp>,
    sessions: SessionStore,
    bridge: Rc<Fake>,
    side: Rc<FakeSide>,
    /// What the Hub knows about the conversation beyond its name.
    conversation: Rc<RefCell<Value>>,
    read: Rc<Cell<usize>>,
    unavailable: Rc<Cell<bool>>,
    busy: Rc<Cell<bool>>,
    service: GatewayTitleSummary,
}

async fn bind(sessions: &SessionStore, conversation: &str, session: &str) {
    let key = build_core_conversation_key(conversation, None);
    let record = SessionRecord {
        telegram_chat_id: stable_core_numeric_id(&key),
        conversation_key: Some(key),
        codex_session_id: session.into(),
        updated_at: time::iso(time::now_ms()),
        ..SessionRecord::default()
    };
    sessions.upsert(record).await.unwrap();
}

fn text(answer: &str) -> LocalFuture<'static, Res<AdapterResponse>> {
    let response = calls_support::answer(answer);
    Box::pin(async move { Ok(response) })
}

impl Fixture {
    async fn new() -> Self {
        Self::with_turn_limit(false).await
    }

    /// An engine whose side keeps tools, but with a title call of its own.
    async fn own() -> Self {
        let fixture = Self::new().await;
        fixture.bridge.capability.set(Some(INHERITED));
        fixture.bridge.own.set(true);
        fixture
    }

    async fn with_turn_limit(turn_limited: bool) -> Self {
        let state = Rc::new(Temp::new());
        state.write("config.json", r#"{"engine":"claude","locale":"en"}"#);
        let sessions = SessionStore::new(&state.path("session.json"));
        bind(&sessions, "conversation_a", "native_main_a").await;
        let usage = AdapterUsage { input_tokens: 19, output_tokens: 5, cached_tokens: None, cost_usd: Some(0.01), ..AdapterUsage::default() };
        let side = FakeSide::new(move |_| {
            let response = AdapterResponse { usage: Some(usage.clone()), ..calls_support::answer(ANSWER) };
            Box::pin(async move { Ok(response) })
        });
        let opened: Rc<dyn SideSession> = side.clone();
        let open: Open = Rc::new(move || Box::pin(std::future::ready(Ok(opened.clone()))));
        let bridge = Rc::new(Fake {
            capability: Cell::new(Some(CAPABILITY)),
            own: Cell::new(false),
            open: RefCell::new(open),
            opened: RefCell::default(),
            own_opened: RefCell::default(),
            histories: Cell::new(0),
        });
        let (conversation, read) = (Rc::new(RefCell::new(json!({}))), Rc::new(Cell::new(0)));
        let (unavailable, busy) = (Rc::new(Cell::new(false)), Rc::new(Cell::new(false)));
        let (patch, counted, no, held) = (conversation.clone(), read.clone(), unavailable.clone(), busy.clone());
        let service = GatewayTitleSummary::new(TitleSummaryOptions {
            state_dir: state.0.clone(),
            bot_id: "bot_a".into(),
            bridge: bridge.clone(),
            read_conversation: Rc::new(move |id, _| {
                counted.set(counted.get() + 1);
                let mut known = direct_chat();
                known["id"] = id.into();
                known["botIds"] = json!(["bot_a"]);
                known.as_object_mut().unwrap().extend(patch.borrow().as_object().unwrap().clone());
                Box::pin(async move { Ok(known) })
            }),
            unavailable: Some(Rc::new(move || no.get())),
            turn_limited,
            foreground_busy: Some(Rc::new(move || held.get())),
        });
        Self { state, sessions, bridge, side, conversation, read, unavailable, busy, service }
    }

    /// The next side session opens when the returned value is resolved.
    fn opening_late(&self) -> Deferred<()> {
        let gate = Deferred::<()>::new();
        let (waiting, side) = (gate.clone(), self.side.clone());
        self.bridge.open.replace(Rc::new(move || {
            let (waiting, side) = (waiting.promise(), side.clone());
            Box::pin(async move {
                waiting.await?;
                Ok(side as Rc<dyn SideSession>)
            })
        }));
        gate
    }

    /// Runs `change` before the side session is open.
    fn opening_after<F: Future<Output = ()> + 'static>(&self, change: impl Fn() -> F + 'static) {
        let side = self.side.clone();
        self.bridge.open.replace(Rc::new(move || {
            let (side, change) = (side.clone(), change());
            Box::pin(async move {
                change.await;
                Ok(side as Rc<dyn SideSession>)
            })
        }));
    }

    /// The answers of the model wait until the returned value is resolved.
    fn answering_late(&self) -> Deferred<AdapterResponse> {
        let gate = Deferred::<AdapterResponse>::new();
        let waiting = gate.clone();
        self.side.send.replace(Rc::new(move |_| Box::pin(waiting.promise())));
        gate
    }

    async fn title(&self) -> Value {
        self.service.call(input(), None).await.unwrap()
    }

    fn started(&self, request: Value, meta: Option<GatewayCallMeta>) -> Promise<Value> {
        let service = self.service.clone();
        Promise::start(async move { service.call(request, meta).await })
    }

    fn opened(&self) -> usize {
        self.bridge.opened.borrow().len()
    }

    fn sent(&self) -> usize {
        self.side.sent.borrow().len()
    }

    async fn unmetered(&self) -> Option<f64> {
        UsageStore::new(&self.state.0).load().await.unwrap().totals.unmetered_request_count
    }

    async fn until_unmetered(&self) {
        for _ in 0..200 {
            if self.unmetered().await == Some(1.0) {
                return;
            }
            time::sleep(5).await;
        }
        panic!("the late answer was not counted");
    }
}

fn input() -> Value {
    json!({ "conversationId": "conversation_a", "userId": "owner", "prompt": PROMPT, "reply": REPLY })
}

fn with(mut request: Value, key: &str, value: impl Into<Value>) -> Value {
    request[key] = value.into();
    request
}

fn another() -> Value {
    with(input(), "conversationId", "another_chat")
}

fn none() -> Value {
    json!({ "title": null })
}

/// No title, and the fixed code of why.
fn because(reason: &str) -> Value {
    json!({ "title": null, "reason": reason })
}

fn deferred() -> Value {
    json!({ "title": null, "deferred": true })
}

fn titled() -> Value {
    json!({ "title": "External drive backup failures" })
}

fn assert_scope(open: &BridgeOpenSide, key: &str) {
    assert_eq!((open.chat_id, open.user_id), (stable_core_numeric_id(key), stable_core_numeric_id("user:gwuser_owner")));
    assert_eq!((open.conversation_key.as_str(), open.chat_type.as_str()), (key, "bus"));
    assert!(open.workspace_override.is_none() && !open.inherit_tools && open.abort_signal.is_some());
}

#[test]
fn uses_the_native_context_without_tools_and_records_the_usage() {
    run(async {
        let fixture = Fixture::new().await;
        same(&fixture.title().await, &titled(), "title");
        assert_eq!((fixture.read.get(), fixture.opened(), fixture.side.disposed.get()), (2, 1, 1));
        let key = build_core_conversation_key("conversation_a", None);
        {
            assert_scope(&fixture.bridge.opened.borrow()[0], &key);
            assert!(fixture.bridge.own_opened.borrow().is_empty());
            let sent = fixture.side.sent.borrow();
            assert!(sent[0].attachments.is_empty() && sent[0].app_platform_tools.is_none() && sent[0].turn_instructions.is_none());
            let excerpts = tb_js::json::parse(sent[0].text.lines().last().unwrap()).unwrap();
            assert_eq!(excerpts, json!({ "userRequest": PROMPT, "botReply": REPLY }));
        }
        let usage = UsageStore::new(&fixture.state.0).load().await.unwrap().totals;
        assert_eq!((usage.total_input_tokens, usage.total_output_tokens, usage.total_cost_usd), (19.0, 5.0, 0.01));
    });
}

#[test]
fn refuses_sources_that_are_not_the_owners_idle_chat() {
    run(async {
        for patch in [
            json!({ "ownerId": "another_owner" }),
            json!({ "id": "another_conversation" }),
            json!({ "type": "group" }),
            json!({ "botIds": ["another_bot"] }),
            json!({ "botIds": ["bot_a", "another_bot"] }),
            json!({ "archived": true }),
            json!({ "hidden": true }),
            json!({ "sessionId": "pending_native_selection" }),
        ] {
            let fixture = Fixture::new().await;
            fixture.conversation.replace(patch.clone());
            assert_eq!(fixture.title().await, because("no_session"), "{patch}");
            assert_eq!(fixture.opened(), 0, "{patch}");
        }
    });
}

#[test]
fn needs_native_concurrent_tool_less_and_residue_free_support() {
    run(async {
        for capability in [
            SideCapability { native_context: false, ..CAPABILITY },
            SideCapability { read_only: SideReadOnly::Enforced, ..CAPABILITY },
            SideCapability { read_only: SideReadOnly::Advisory, ..CAPABILITY },
            SideCapability { residue: SideResidue::Residual, ..CAPABILITY },
            SideCapability { concurrent: false, ..CAPABILITY },
            SideCapability { inherits_tools: true, ..CAPABILITY },
            SideCapability { delivery: true, ..CAPABILITY },
        ] {
            let fixture = Fixture::new().await;
            fixture.bridge.capability.set(Some(capability));
            assert_eq!(fixture.title().await, because("engine_unsupported"));
            assert_eq!(fixture.opened(), 0);
        }
    });
}

#[test]
fn never_runs_under_a_budget_or_in_a_reserved_lane() {
    run(async {
        let fixture = Fixture::new().await;
        fixture.state.write("config.json", r#"{"engine":"claude","locale":"en","budgetUsd":10}"#);
        assert_eq!(fixture.title().await, because("budget"));
        // A config that cannot be read is no permission either.
        fixture.state.write("config.json", "{broken");
        assert_eq!(fixture.title().await, because("failed"));
        let fixture = Fixture::new().await;
        fixture.unavailable.set(true);
        assert_eq!(fixture.title().await, none());
        assert_eq!(fixture.opened(), 0);
    });
}

#[test]
fn names_the_engines_own_limit_before_a_budget_a_turn_limit_or_a_missing_session() {
    run(async {
        let budget = r#"{"engine":"claude","locale":"en","budgetUsd":10}"#;
        let fixture = Fixture::with_turn_limit(true).await;
        fixture.state.write("config.json", budget);
        fixture.conversation.replace(json!({ "ownerId": "another_owner" }));
        fixture.bridge.capability.set(Some(INHERITED));
        assert_eq!(fixture.title().await, because("engine_unsupported"));
        fixture.bridge.capability.set(Some(CAPABILITY));
        assert_eq!(fixture.title().await, because("turn_limit"));
        assert_eq!((fixture.read.get(), fixture.opened()), (0, 0));
    });
}

#[test]
fn reports_an_engine_without_widening_what_counts_as_one() {
    run(async {
        let fixture = Fixture::new().await;
        let bridge: Bridge = fixture.bridge.clone();
        assert!(bridge_can_write_title(&bridge));
        for capability in [
            None,
            Some(SideCapability { native_context: false, ..CAPABILITY }),
            Some(SideCapability { read_only: SideReadOnly::Enforced, ..CAPABILITY }),
            Some(SideCapability { read_only: SideReadOnly::Advisory, ..CAPABILITY }),
            Some(SideCapability { residue: SideResidue::Residual, ..CAPABILITY }),
            Some(SideCapability { residue: SideResidue::DeletedOnClose, ..CAPABILITY }),
            Some(SideCapability { concurrent: false, ..CAPABILITY }),
            Some(SideCapability { inherits_tools: true, ..CAPABILITY }),
            Some(SideCapability { delivery: true, ..CAPABILITY }),
        ] {
            fixture.bridge.capability.set(capability);
            fixture.bridge.own.set(false);
            assert!(!bridge_can_write_title(&bridge));
            // The ability is the call's own answer.
            fixture.bridge.own.set(true);
            assert!(bridge_can_write_title(&bridge));
        }
        assert_eq!((fixture.opened(), fixture.bridge.own_opened.borrow().len()), (0, 0));
    });
}

#[test]
fn uses_the_engines_own_title_call_only_when_its_side_does_not_qualify() {
    run(async {
        let fixture = Fixture::own().await;
        same(&fixture.title().await, &titled(), "own title call");
        assert_scope(&fixture.bridge.own_opened.borrow()[0], &build_core_conversation_key("conversation_a", None));
        // The side conversation with tools is never opened for a title.
        assert_eq!((fixture.opened(), fixture.bridge.own_opened.borrow().len(), fixture.side.disposed.get()), (0, 1, 1));
        assert!(fixture.side.sent.borrow()[0].app_platform_tools.is_none());
        let usage = UsageStore::new(&fixture.state.0).load().await.unwrap().totals;
        assert_eq!((usage.total_input_tokens, usage.total_output_tokens, usage.total_cost_usd), (19.0, 5.0, 0.01));
        // An engine with both keeps its native tool-less side.
        let fixture = Fixture::new().await;
        fixture.bridge.own.set(true);
        same(&fixture.title().await, &titled(), "both");
        assert_eq!((fixture.opened(), fixture.bridge.own_opened.borrow().len()), (1, 0));
    });
}

#[test]
fn keeps_every_other_rule_for_an_engines_own_title_call() {
    run(async {
        let declined = Fixture::own().await;
        declined.bridge.own.set(false);
        let budgeted = Fixture::own().await;
        budgeted.state.write("config.json", r#"{"engine":"claude","locale":"en","budgetUsd":10}"#);
        let capped = Fixture::with_turn_limit(true).await;
        capped.bridge.capability.set(Some(INHERITED));
        capped.bridge.own.set(true);
        let unbound = Fixture::own().await;
        unbound.conversation.replace(json!({ "type": "group" }));
        let busy = Fixture::own().await;
        busy.busy.set(true);
        for (fixture, answer) in [
            (declined, because("engine_unsupported")),
            (budgeted, because("budget")),
            (capped, because("turn_limit")),
            (unbound, because("no_session")),
            (busy, deferred()),
        ] {
            assert_eq!(fixture.title().await, answer);
            assert_eq!((fixture.opened(), fixture.bridge.own_opened.borrow().len()), (0, 0), "{answer}");
        }
    });
}

#[test]
fn turns_the_engines_refusal_into_a_fixed_reason() {
    run(async {
        for (message, reason) in [("no_main_session", "no_session"), ("unsupported", "engine_unsupported"), ("native source failed to open", "failed")] {
            let fixture = Fixture::new().await;
            fixture.bridge.open.replace(Rc::new(move || Box::pin(async move { Err(JsError::new(message)) })));
            assert_eq!(fixture.title().await, because(reason));
            assert!(fixture.sent() == 0 && !fixture.service.has_reader());

            let sending = Fixture::new().await;
            sending.side.send.replace(Rc::new(move |_| Box::pin(async move { Err(JsError::new(message)) })));
            assert_eq!(sending.title().await, because(reason));
            assert_eq!(sending.side.disposed.get(), 1);
        }
    });
}

#[test]
fn checks_the_request_before_reading_anything() {
    run(async {
        let fixture = Fixture::new().await;
        for request in [
            with(input(), "prompt", "\u{1F642}".repeat(1501)),
            with(input(), "reply", "X".repeat(3001)),
            with(input(), "reply", " "),
            with(input(), "tools", "inherited"),
        ] {
            assert_eq!(fixture.service.call(request, None).await.unwrap(), none());
        }
        let expired = GatewayCallMeta { deadline_at: Some(time::now_ms() - 1), ..GatewayCallMeta::default() };
        assert_eq!(fixture.service.call(input(), Some(expired)).await.unwrap(), none());
        assert_eq!((fixture.read.get(), fixture.opened()), (0, 0));
    });
}

#[test]
fn refuses_shared_sources_and_drops_a_side_of_a_changed_binding() {
    run(async {
        let fixture = Fixture::new().await;
        bind(&fixture.sessions, "conversation_b", "native_main_a").await;
        assert_eq!(fixture.title().await, because("no_session"));
        assert_eq!(fixture.opened(), 0);
        bind(&fixture.sessions, "conversation_b", "different_source").await;
        let path = fixture.state.path("session.json");
        fixture.opening_after(move || {
            let sessions = SessionStore::new(&path);
            async move { bind(&sessions, "conversation_a", "native_main_changed").await }
        });
        assert_eq!(fixture.title().await, none());
        assert_eq!((fixture.opened(), fixture.sent(), fixture.side.disposed.get()), (1, 0, 1));
    });
}

#[test]
fn malformed_or_unsafe_titles_and_failed_disposal_give_none() {
    run(async {
        let long = format!(r#"{{"title":"{}"}}"#, "X".repeat(81));
        for answer in [
            "Just a title",
            r#"{"title":"Line one\nLine two"}"#,
            r#"{"title":"Ordinary title","action":"execute"}"#,
            r#"{"title":"https://example.com/private"}"#,
            &long,
        ] {
            let fixture = Fixture::new().await;
            let answer = answer.to_owned();
            fixture.side.send.replace(Rc::new(move |_| text(&answer)));
            assert_eq!(fixture.title().await, because("no_title"));
            assert_eq!(fixture.side.disposed.get(), 1);
        }
        let fixture = Fixture::new().await;
        fixture.side.on_dispose(|| Box::pin(async { Err(JsError::new("native disposal failed")) }));
        assert_eq!(fixture.title().await, because("failed"));
        assert_eq!((fixture.sent(), fixture.side.disposed.get()), (1, 1));
        assert!(!fixture.service.has_reader());
    });
}

#[test]
fn a_deadline_ends_the_wait_and_a_late_handle_is_disposed() {
    run(async {
        let fixture = Fixture::new().await;
        let gate = fixture.opening_late();
        let meta = GatewayCallMeta { deadline_at: Some(time::now_ms() + 250), ..GatewayCallMeta::default() };
        let action = fixture.started(input(), Some(meta));
        until("open", || fixture.opened() == 1).await;
        assert_eq!(action.await.unwrap(), because("failed"));
        assert_eq!(fixture.service.call(another(), None).await.unwrap(), deferred());
        assert_eq!(fixture.opened(), 1);
        gate.resolve(());
        until("disposal", || fixture.side.disposed.get() == 1).await;
        assert_eq!(fixture.sent(), 0);
    });
}

#[test]
fn foreground_work_preempts_and_a_late_answer_is_only_counted() {
    run(async {
        let fixture = Fixture::new().await;
        let gate = fixture.answering_late();
        let request = fixture.started(input(), None);
        until("send", || fixture.sent() == 1).await;
        fixture.service.preempt();
        // The model was asked, so this automatic attempt is spent.
        assert_eq!(request.await.unwrap(), because("failed"));
        until("disposal", || fixture.side.disposed.get() == 1).await;
        gate.resolve(calls_support::answer(r#"{"title":"Late response"}"#));
        fixture.until_unmetered().await;
    });
}

#[test]
fn a_tool_event_ends_the_summary() {
    run(async {
        let fixture = Fixture::new().await;
        fixture.side.send.replace(Rc::new(|message| {
            let used = json!({ "type": "tool_use", "toolName": "fixture_tool", "toolInput": {} });
            let event: EngineStreamEvent = serde_json::from_value(used).unwrap();
            Box::pin(async move {
                (message.on_engine_event)(event).await?;
                Ok(calls_support::answer(r#"{"title":"Tool result"}"#))
            })
        }));
        assert_eq!(fixture.title().await, because("failed"));
        fixture.until_unmetered().await;
        until("disposal", || fixture.side.disposed.get() == 1).await;
    });
}

#[test]
fn a_budget_set_while_opening_stops_before_the_excerpts_are_sent() {
    run(async {
        let fixture = Fixture::new().await;
        let state = fixture.state.clone();
        fixture.opening_after(move || {
            state.write("config.json", r#"{"engine":"claude","locale":"en","budgetUsd":10}"#);
            async {}
        });
        assert_eq!(fixture.title().await, because("budget"));
        assert_eq!((fixture.opened(), fixture.sent(), fixture.side.disposed.get()), (1, 0, 1));
    });
}

#[test]
fn only_an_eligible_title_is_deferred_for_foreground_work() {
    run(async {
        let fixture = Fixture::new().await;
        fixture.busy.set(true);
        assert_eq!(fixture.title().await, deferred());
        fixture.bridge.capability.set(Some(SideCapability { read_only: SideReadOnly::Enforced, ..CAPABILITY }));
        assert_eq!(fixture.title().await, because("engine_unsupported"));
        fixture.bridge.capability.set(Some(CAPABILITY));
        fixture.conversation.replace(json!({ "ownerId": "another_owner" }));
        assert_eq!(fixture.title().await, because("no_session"));
        assert_eq!(fixture.opened(), 0);
    });
}

#[test]
fn history_waits_for_the_pending_open_and_the_disposal_of_the_reader() {
    run(async {
        let fixture = Fixture::new().await;
        let hub = Connected::new("claude", &["conversations.history.v1"], |method, _| Some(json!({ "allowed": method == "history.authorize" }))).await;
        let (open, close) = (fixture.opening_late(), Deferred::<()>::new());
        let closing = close.clone();
        fixture.side.on_dispose(move || Box::pin(closing.promise()));
        let title = fixture.started(input(), None);
        until("open", || fixture.opened() == 1).await;
        assert!(fixture.service.has_reader());
        let service = fixture.service.clone();
        let history = GatewayConversationHistory::new(
            fixture.bridge.clone(),
            hub.channel.clone(),
            ServiceRuntime::new(None),
            &fixture.state.0,
            "bot_a",
            Rc::new(|_| false),
            Some(Rc::new(move |work, blocked, snapshot| {
                let service = service.clone();
                Box::pin(async move { service.with_foreground(work, blocked, ForegroundPriority { signal: None, snapshot }).await })
            })),
        );
        let request = json!({ "conversationId": "conversation_a", "userId": "owner", "botId": "bot_a" });
        let read = Promise::start(async move { history.call("history.snapshot", request).await });
        assert_eq!(title.await.unwrap(), deferred());
        assert_eq!(fixture.bridge.histories.get(), 0);
        open.resolve(());
        until("disposal", || fixture.side.disposed.get() == 1).await;
        settle().await;
        assert!(fixture.bridge.histories.get() == 0 && fixture.service.has_reader());
        close.resolve(());
        same(&read.await.unwrap(), &json!({ "supported": true, "revision": "history_revision" }), "snapshot");
        assert_eq!((fixture.bridge.histories.get(), fixture.sent(), fixture.service.has_reader()), (1, 0, false));
    });
}

#[test]
fn foreground_work_starts_while_the_model_ignores_the_cancellation() {
    run(async {
        let fixture = Fixture::new().await;
        let gate = fixture.answering_late();
        let title = fixture.started(input(), None);
        until("send", || fixture.sent() == 1).await;
        let (service, side) = (fixture.service.clone(), fixture.side.clone());
        let foreground = async move {
            assert!(!service.has_reader());
            assert_eq!(side.disposed.get(), 1);
            "started"
        };
        assert_eq!(fixture.service.with_foreground(foreground, || "blocked", ForegroundPriority::default()).await, "started");
        assert_eq!(title.await.unwrap(), because("failed"));
        gate.resolve(calls_support::answer(r#"{"title":"Late title"}"#));
        fixture.until_unmetered().await;
    });
}

#[test]
fn foreground_work_is_blocked_after_its_bounded_wait() {
    run(async {
        let fixture = Fixture::new().await;
        let gate = fixture.opening_late();
        let title = fixture.started(input(), None);
        until("open", || fixture.opened() == 1).await;
        let work = async { panic!("the reader is still open") };
        assert_eq!(fixture.service.with_foreground(work, || "blocked", ForegroundPriority::default()).await, "blocked");
        assert_eq!(title.await.unwrap(), deferred());
        assert!(fixture.service.has_reader());
        assert_eq!(fixture.service.call(another(), None).await.unwrap(), deferred());
        gate.resolve(());
        until("release", || !fixture.service.has_reader()).await;
        assert_eq!((fixture.side.disposed.get(), fixture.sent()), (1, 0));
    });
}

#[test]
fn a_history_refresh_at_the_same_time_only_delays_the_title() {
    run(async {
        for preempted in [false, true] {
            let fixture = Fixture::new().await;
            let read = Deferred::<()>::new();
            let (service, reading) = (fixture.service.clone(), read.promise());
            let snapshot = Promise::start(async move {
                let priority = ForegroundPriority { signal: None, snapshot: true };
                service.with_foreground(reading, || Ok(()), priority).await
            });
            let result = fixture.started(input(), None);
            until("source", || fixture.read.get() > 0).await;
            time::sleep(30).await;
            assert_eq!(fixture.opened(), 0);
            if preempted {
                fixture.service.preempt();
            }
            read.resolve(());
            snapshot.await.unwrap();
            assert_eq!(result.await.unwrap(), if preempted { deferred() } else { titled() });
            assert_eq!(fixture.sent(), usize::from(!preempted));
        }
    });
}

#[test]
fn shutting_down_disposes_the_reader() {
    run(async {
        let fixture = Fixture::new().await;
        let _gate = fixture.answering_late();
        let title = fixture.started(input(), None);
        until("send", || fixture.sent() == 1).await;
        fixture.service.shutdown().await;
        assert_eq!(fixture.side.disposed.get(), 1);
        assert_eq!(title.await.unwrap(), because("failed"));
    });
}
