//! `src/gateway/agent-bus.ts`: one run of an Agent Bus workspace, observed for
//! the Hub.
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::future::Future;
use std::rc::Rc;

use futures_util::future::select_all;
use indexmap::IndexSet;
use tb_bus::bus_client::{delegate_to_instance, resolve_default_delegation_timeout_ms};
use tb_bus::bus_handler::{BusTalkHandler, create_bus_talk_handler};
use tb_bus::bus_protocol::{BUS_PROTOCOL_ERROR, BusProtocolErrorInput, BusTalkRequest, bus_protocol_error};
use tb_bus::bus_server::MAX_BODY_BYTES;
use tb_bus::error_presentation::bus_failure_detail;
use tb_bus::stage_instructions::with_bus_stage_instruction;
use tb_core_api::{AgentBusRun, Bridge, BusDelegateInput, BusTalkResponse, DelegateToInstance, ServiceRuntime, TurnInput, TurnResponse};
use tb_js::json::ValueExt;
use tb_js::string::{head16, len16};
use tb_js::{AbortController, AbortSignal, JsError, Map, Promise, Res, Value, obj, spawn};
use tb_protocol::agent_bus::{AGENT_BUS_RECORD_PROMPT_CHARS, AGENT_BUS_RECORD_TEXT_BYTES};

use crate::bridge_layer::BridgeLayer;
use crate::transport::Enqueued;

const EARLY_STOP_LIMIT: usize = 256;
/// Requests of one run that a member Bot's Bus server admits at the same time.
const ADMITTED_PER_MEMBER: usize = 4;

/// Live controllers keyed by Hub run ID, so a Hub stop aborts exactly one run.
#[derive(Clone, Default)]
pub struct GatewayAgentBusRuns(Rc<Runs>);

#[derive(Default)]
struct Runs {
    live: RefCell<HashMap<String, AbortController>>,
    early: RefCell<IndexSet<String>>,
}

fn stopped() -> JsError {
    JsError::new("agent_bus_stopped")
}

impl GatewayAgentBusRuns {
    pub fn open(&self, run_id: &str, stop_requested: bool) -> AbortController {
        let controller = AbortController::new();
        if stop_requested || self.0.early.borrow_mut().shift_remove(run_id) {
            controller.abort_with(stopped());
        }
        self.0.live.borrow_mut().insert(run_id.to_owned(), controller.clone());
        controller
    }

    pub fn close(&self, run_id: &str, controller: &AbortController) {
        let mut live = self.0.live.borrow_mut();
        if live.get(run_id).is_some_and(|known| known.signal().same(&controller.signal())) {
            live.remove(run_id);
        }
    }

    /// A stop may race the input frame; remember a bounded set of early stops.
    pub fn stop(&self, run_id: &str, only_if_live: bool) -> bool {
        let live = self.0.live.borrow().get(run_id).cloned();
        if let Some(controller) = live {
            controller.abort_with(stopped());
            return true;
        }
        if only_if_live {
            return false;
        }
        let mut early = self.0.early.borrow_mut();
        early.insert(run_id.to_owned());
        if early.len() > EARLY_STOP_LIMIT {
            early.shift_remove_index(0);
        }
        false
    }
}

/// `AgentBusDispatch`
#[derive(Clone, Default)]
struct Dispatch {
    run_id: String,
    members: Vec<String>,
    coordinator_conversation_id: Option<String>,
    conversations: Option<Vec<String>>,
    instructions: Vec<String>,
    coordinator_instruction: Option<String>,
    stop_requested: bool,
}

impl Dispatch {
    fn read(value: &Value) -> Self {
        let text = |key| value.str_prop(key).map(str::to_owned);
        let texts = |key| -> Option<Vec<String>> { Some(value.arr_prop(key)?.iter().filter_map(|item| item.as_str().map(str::to_owned)).collect()) };
        Self {
            run_id: text("runId").unwrap_or_default(),
            members: texts("members").unwrap_or_default(),
            coordinator_conversation_id: text("coordinatorConversationId"),
            conversations: texts("conversations"),
            instructions: texts("instructions").unwrap_or_default(),
            coordinator_instruction: text("coordinatorInstruction").filter(|text| !text.is_empty()),
            stop_requested: value.bool_prop("stopRequested") == Some(true),
        }
    }
}

/// `transport.enqueue`
pub type Enqueue = Rc<dyn Fn(&str, Value) -> Res<Enqueued>>;

pub struct ObserveInput {
    pub enqueue: Enqueue,
    pub runs: GatewayAgentBusRuns,
    pub bot_id: String,
    pub message_id: String,
    /// The Hub's `AgentBusDispatch`.
    pub dispatch: Value,
    pub runtime: ServiceRuntime,
    pub bridge: Bridge,
    pub on_warning: Option<Rc<dyn Fn(&str)>>,
}

struct Outcome {
    result: &'static str,
    detail: Option<String>,
}

struct Run {
    enqueue: Enqueue,
    runs: GatewayAgentBusRuns,
    bot_id: String,
    message_id: String,
    dispatch: Dispatch,
    bridge: Bridge,
    on_warning: Option<Rc<dyn Fn(&str)>>,
    delegate: DelegateToInstance,
    controller: AbortController,
    sequence: Cell<u32>,
    outcome: RefCell<Option<Outcome>>,
    cancelled_stage: Cell<bool>,
    first_failure: RefCell<Option<String>>,
    durable: RefCell<Vec<Promise<()>>>,
    /// One handler per state directory: it numbers its synthetic chats itself.
    local_handlers: RefCell<HashMap<String, BusTalkHandler>>,
    /// Stages that have not settled, per member Bot.
    admitted: RefCell<HashMap<String, Vec<Promise<()>>>>,
}

/// Observes one Hub-dispatched run without changing how it executes: member
/// work still goes through the real Bus client (permissions, budget, timeout,
/// abort), and local coordinator turns through the same bridge.
pub struct ObservedAgentBusRun {
    pub runtime: ServiceRuntime,
    pub bridge: Bridge,
    run: Rc<Run>,
}

pub fn observe_agent_bus_run(input: ObserveInput) -> ObservedAgentBusRun {
    let dispatch = Dispatch::read(&input.dispatch);
    let controller = input.runs.open(&dispatch.run_id, dispatch.stop_requested);
    let delegate = input.runtime.bus.delegate_to_instance.clone().unwrap_or_else(|| Rc::new(|args| Box::pin(delegate_to_instance(args))));
    let run = Rc::new(Run {
        enqueue: input.enqueue,
        runs: input.runs,
        bot_id: input.bot_id,
        message_id: input.message_id,
        dispatch,
        bridge: input.bridge.clone(),
        on_warning: input.on_warning,
        delegate,
        controller,
        sequence: Cell::new(0),
        outcome: RefCell::default(),
        cancelled_stage: Cell::new(false),
        first_failure: RefCell::default(),
        durable: RefCell::default(),
        local_handlers: RefCell::default(),
        admitted: RefCell::default(),
    });

    let mut runtime = input.runtime;
    let (delegating, started, finished) = (run.clone(), run.clone(), run.clone());
    runtime.bus.delegate_to_instance = Some(Rc::new(move |args| Box::pin(Promise::start(delegating.clone().delegate_to_member(args)))));
    runtime.bus.agent_bus_run = Some(AgentBusRun {
        signal: run.controller.signal(),
        started: Rc::new(move || started.report("run.started", Map::new())),
        outcome: Rc::new(move |result, detail| {
            let detail = detail.filter(|detail| !detail.is_empty()).map(str::to_owned);
            *finished.outcome.borrow_mut() = Some(Outcome { result, detail });
        }),
    });
    let turns = run.clone();
    let bridge: Bridge = Rc::new(BridgeLayer {
        inner: input.bridge,
        handle_authorized_message: Rc::new(move |turn| Box::pin(Promise::start(turns.clone().coordinate(turn)))),
        restart_conversation_session: None,
        allow_access: false,
    });
    ObservedAgentBusRun { runtime, bridge, run }
}

impl Run {
    fn warn(&self, code: &str) {
        if let Some(on_warning) = &self.on_warning {
            on_warning(code);
        }
    }

    /// Each report enters the durable outbox immediately, in order. The outbox
    /// sends and replays in that order, so the input's later ack can never
    /// overtake a report, however slow the Hub's responses are. The Hub ignores
    /// reports for a run it has already settled.
    fn report(self: &Rc<Self>, kind: &str, event: Map<String, Value>) {
        let params = obj! { "type": kind, ..event, "runId": self.dispatch.run_id.as_str(), "messageId": self.message_id.as_str() };
        let persisted = match (self.enqueue)("agentBus.event", params) {
            Ok(Enqueued { persisted, response }) => {
                let run = self.clone();
                spawn(async move {
                    if response.await.is_err() {
                        run.warn("agent_bus_event_failed");
                    }
                });
                persisted
            }
            Err(error) => Promise::rejected(error),
        };
        self.durable.borrow_mut().push(persisted.clone());
        // Observe early rejections without swallowing them: `finish` must fail the
        // input's durable receipt if any report could not enter the outbox.
        let run = self.clone();
        spawn(async move {
            if persisted.await.is_err() {
                run.warn("agent_bus_event_unpersisted");
            }
        });
    }

    async fn stage<T>(
        self: &Rc<Self>,
        bot_id: &str,
        prompt: &str,
        signal: Option<&AbortSignal>,
        conversation_id: Option<&str>,
        execute: impl Future<Output = Res<T>>,
        text: impl Fn(&T) -> &str,
    ) -> Res<T> {
        // A queued step rejected before execution is not a member stage/record.
        let stopped = self.controller.signal();
        if stopped.is_aborted() || signal.is_some_and(AbortSignal::is_aborted) {
            self.cancelled_stage.set(true);
            stopped.throw_if_aborted()?;
            tb_js::abort::check(signal)?;
        }
        self.sequence.set(self.sequence.get() + 1);
        let stage_id = format!("s{}", self.sequence.get());
        let mut stage = Map::from_iter([("stageId".to_owned(), stage_id.into()), ("botId".to_owned(), bot_id.into())]);
        if let Some(id) = conversation_id {
            stage.insert("conversationId".to_owned(), id.into());
        }
        let with = |more: Vec<(&str, String)>| {
            let mut event = stage.clone();
            event.extend(more.into_iter().map(|(key, value)| (key.to_owned(), value.into())));
            event
        };
        self.report("stage.started", with(vec![("prompt", excerpt(prompt))]));
        let result = execute.await;
        let end = match &result {
            Ok(result) => with(vec![("status", "completed".to_owned()), ("text", clip(text(result)))]),
            Err(error) => {
                let cancelled =
                    stopped.is_aborted() || signal.is_some_and(AbortSignal::is_aborted) || error.is(BUS_PROTOCOL_ERROR) && error.has_code("cancelled");
                if cancelled {
                    self.cancelled_stage.set(true);
                    with(vec![("status", "cancelled".to_owned())])
                } else {
                    let message = failure_message(error);
                    self.first_failure.borrow_mut().get_or_insert_with(|| message.clone());
                    with(vec![("status", "failed".to_owned()), ("error", message)])
                }
            }
        };
        self.report("stage.finished", end);
        result
    }

    async fn delegate_to_member(self: Rc<Self>, mut args: BusDelegateInput) -> Res<BusTalkResponse> {
        let dispatch = &self.dispatch;
        // Bind by the explicit workflow slot, never by call/completion order. Crew
        // revisits roles and fan requests finish out of order.
        let index = args.agent_bus_member_index;
        let conversation_id = match &dispatch.conversations {
            Some(conversations) => index
                .filter(|index| dispatch.members.get(*index) == Some(&args.target_instance))
                .and_then(|index| conversations.get(index))
                .filter(|id| !id.is_empty())
                .map(Some),
            None => dispatch.members.contains(&args.target_instance).then_some(None),
        };
        let Some(conversation_id) = conversation_id else {
            return Err(refused("agent_bus_target_not_in_run", "peer_not_allowed"));
        };
        // The immutable dispatch slot owns its task, including duplicate Bots.
        // Compose after authorization and before both observation and execution.
        let instruction = index.and_then(|index| dispatch.instructions.get(index)).map(String::as_str);
        args.prompt = with_bus_stage_instruction(&args.prompt, instruction);
        let stopped = self.controller.signal();
        let signal = match &args.abort_signal {
            Some(own) => AbortSignal::any([own.clone(), stopped]),
            None => stopped,
        };
        // A fan may contain eleven slots on one Bot; its existing Bus server
        // admits eight requests. Leave room for other work. Waiting slots have
        // no running stage/record yet.
        let target = args.target_instance.clone();
        loop {
            let running = self.admitted.borrow().get(&target).cloned().unwrap_or_default();
            if running.len() < ADMITTED_PER_MEMBER {
                break;
            }
            let _ = select_all(running).await;
            signal.throw_if_aborted()?;
        }
        let (run, conversation_id) = (self.clone(), conversation_id.cloned());
        let task = Promise::start(async move {
            let (target, prompt) = (args.target_instance.clone(), args.prompt.clone());
            args.abort_signal = Some(signal.clone());
            let bound = conversation_id.as_deref();
            let work = async {
                if args.target_instance == run.bot_id { run.play_local_role(args, &signal, bound.is_some()).await } else { (run.delegate)(args).await }
            };
            run.stage(&target, &prompt, Some(&signal), bound, work, |result| &result.text).await
        });
        let settled = {
            let task = task.clone();
            Promise::start(async move {
                let _ = task.await;
                Ok(())
            })
        };
        self.admitted.borrow_mut().entry(target.clone()).or_default().push(settled.clone());
        let result = task.await;
        if let Some(running) = self.admitted.borrow_mut().get_mut(&target) {
            running.retain(|other| !other.same(&settled));
        }
        result
    }

    /// A role on the coordinator Bot is local work authorized by the Hub's
    /// fixed snapshot. Use the existing temporary-session/accounting handler;
    /// no self-peer grant, socket loop, chat-history access or observer nesting.
    async fn play_local_role(self: &Rc<Self>, args: BusDelegateInput, signal: &AbortSignal, bound: bool) -> Res<BusTalkResponse> {
        if !bound || args.depth != 0 {
            return Err(refused("agent_bus_invalid_local_stage", "peer_not_allowed"));
        }
        if tb_js::json::stringify(&obj! { "prompt": args.prompt.as_str() }).len() > MAX_BODY_BYTES {
            return Err(refused("agent_bus_request_too_large", "request_too_large"));
        }
        let handler = self.local_handler(&args.state_dir);
        let timeout = args.timeout_ms.unwrap_or_else(resolve_default_delegation_timeout_ms);
        let timed = AbortSignal::any([signal.clone(), AbortSignal::timeout(timeout)]);
        let request = BusTalkRequest { from_instance: self.bot_id.clone(), prompt: args.prompt, depth: 1, ..BusTalkRequest::default() };
        let result = handler(request, timed.clone()).await?;
        if timed.is_aborted() && !signal.is_aborted() {
            return Err(refused("agent_bus_local_stage_timeout", "timeout"));
        }
        if !result.success {
            return Err(refused(result.error.as_deref().unwrap_or("agent_bus_failed"), result.error_code.as_deref().unwrap_or("unknown")));
        }
        Ok(result)
    }

    fn local_handler(self: &Rc<Self>, state_dir: &str) -> BusTalkHandler {
        if let Some(handler) = self.local_handlers.borrow().get(state_dir) {
            return handler.clone();
        }
        let (bridge, run_id) = (self.bridge.clone(), self.dispatch.run_id.clone());
        // Handler-local synthetic chat IDs may coincide with another run or
        // the network listener. Temporary roles also need a unique lock scope.
        let turns: Bridge = Rc::new(BridgeLayer {
            inner: self.bridge.clone(),
            handle_authorized_message: Rc::new(move |mut turn: TurnInput| {
                turn.conversation_key = Some(format!("agent-bus-local:{run_id}:{}", turn.session_id_override.as_deref().unwrap_or("undefined")));
                let bridge = bridge.clone();
                Box::pin(async move { bridge.handle_authorized_message(turn).await })
            }),
            restart_conversation_session: None,
            allow_access: false,
        });
        let handler = create_bus_talk_handler(turns, state_dir, &self.bot_id);
        self.local_handlers.borrow_mut().insert(state_dir.to_owned(), handler.clone());
        handler
    }

    /// Coordinator work is recorded only as status; its output reaches its own chat.
    async fn coordinate(self: Rc<Self>, mut turn: TurnInput) -> Res<TurnResponse> {
        let own = turn.abort_signal.take();
        let stopped = self.controller.signal();
        turn.abort_signal = Some(match &own {
            Some(own) => AbortSignal::any([own.clone(), stopped]),
            None => stopped,
        });
        let instruction = self.dispatch.coordinator_instruction.as_deref();
        turn.text = with_bus_stage_instruction(&turn.text, instruction);
        let recorded = if instruction.is_some() { turn.text.clone() } else { String::new() };
        let work = self.bridge.handle_authorized_message(turn);
        let conversation_id = self.dispatch.coordinator_conversation_id.as_deref();
        self.stage(&self.bot_id, &recorded, own.as_ref(), conversation_id, work, |result| &result.response.text).await
    }

    async fn persisted(&self) -> Res {
        let durable = self.durable.borrow().clone();
        for report in durable {
            report.await?;
        }
        Ok(())
    }
}

impl ObservedAgentBusRun {
    /// Reports the run's own terminal state before its input is acknowledged.
    pub async fn finish(&self, error: Option<&JsError>) -> Res {
        let run = &self.run;
        let (status, detail) = {
            let outcome = run.outcome.borrow();
            let result = outcome.as_ref().map(|outcome| outcome.result);
            // Chat Stop can end the core workflow between stages without aborting
            // this Bus controller or producing a cancelled stage observation.
            let status = if error.is_none() && result == Some("success") {
                "completed"
            } else if run.controller.signal().is_aborted() || run.cancelled_stage.get() || result == Some("stopped") {
                "cancelled"
            } else {
                "failed"
            };
            let detail = match (error, outcome.as_ref()) {
                (Some(error), _) => failure_message(error),
                (None, Some(outcome)) => outcome.detail.clone().or_else(|| run.first_failure.borrow().clone()).unwrap_or_else(|| "agent_bus_failed".to_owned()),
                (None, None) => "agent_bus_not_executed".to_owned(),
            };
            (status, detail)
        };
        // Only local writes are awaited, never Hub responses. Do not publish a
        // terminal state over missing evidence. Propagating a persistence error
        // lets Gateway retain a failed receipt and settle without rerunning work.
        let result = async {
            run.persisted().await?;
            let mut end = Map::from_iter([("status".to_owned(), Value::from(status))]);
            if status == "failed" {
                end.insert("error".to_owned(), head16(&detail, 500).into());
            }
            run.report("run.finished", end);
            run.persisted().await
        }
        .await;
        run.runs.close(&run.dispatch.run_id, &run.controller);
        result
    }
}

fn refused(message: &str, code: &str) -> JsError {
    bus_protocol_error(BusProtocolErrorInput { message: message.to_owned(), code: code.to_owned(), ..Default::default() })
}

fn failure_message(error: &JsError) -> String {
    match bus_failure_detail(error) {
        detail if detail.is_empty() => "agent_bus_failed".to_owned(),
        detail => head16(&detail, 500).to_owned(),
    }
}

/// The record limit counts UTF-16 units and never splits a character; the
/// member still receives the full prompt.
fn excerpt(prompt: &str) -> String {
    if len16(prompt) <= AGENT_BUS_RECORD_PROMPT_CHARS {
        return prompt.to_owned();
    }
    format!("{}\n\n…（已截断）", head16(prompt, AGENT_BUS_RECORD_PROMPT_CHARS))
}

fn clip(text: &str) -> String {
    if text.len() <= AGENT_BUS_RECORD_TEXT_BYTES {
        return text.to_owned();
    }
    let end = text.floor_char_boundary(AGENT_BUS_RECORD_TEXT_BYTES);
    format!("{}\n\n…（记录已截断）", &text[..end])
}
