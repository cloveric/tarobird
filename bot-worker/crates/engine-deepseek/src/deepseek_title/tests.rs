//! `tests/deepseek-title.test.ts`, as far as the worker's side of the pipe
//! goes. What the plugin does with a request is tested there.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use async_trait::async_trait;
use tb_engine_api::errors::failed_turn_usage;
use tb_engine_api::{EngineAdapter, OpenTitleInput, SideMessage, SideSession, event_sink};
use tb_engine_kit::child::Pipe;
use tb_engine_kit::native_app_pipe::{NativeAppPipe, PipeHandler};
use tb_js::{AbortController, AbortSignal, Promise, bail, json};

use super::*;
use crate::deepseek_app_tools::DeepSeekAppTools;
use crate::deepseek_harness_adapter::{DeepSeekHarnessAdapter, DeepSeekHarnessAdapterOptions, DeepSeekHarnessGateway, DeepSeekHarnessModelSelection};
use crate::deepseek_harness_protocol::{ProtocolHandlers, Receipt, ReplyError};
use crate::testing::run;

const TITLE: &str = "{\"title\":\"T\"}";

fn used() -> AdapterUsage {
    AdapterUsage { input_tokens: 100, output_tokens: 9, cached_tokens: Some(8), ..AdapterUsage::default() }
}

fn route(model: &str) -> Option<DeepSeekTitleRoute> {
    Some(DeepSeekTitleRoute { provider: "deepseek".into(), model: model.into() })
}

fn never() -> AbortSignal {
    AbortController::new().signal()
}

fn message<T>(result: Res<T>) -> String {
    result.err().map(|error| error.message().to_owned()).unwrap_or_default()
}

#[test]
fn takes_only_replies_the_plugin_may_give() {
    let usage = json!({ "inputTokens": 100, "outputTokens": 9, "cachedTokens": 8 });
    let of = |reply: Value| DeepSeekTitleReply::of(Some(&reply)).ok();
    let written = |usage| Some(DeepSeekTitleReply::Written { text: TITLE.into(), usage });
    assert_eq!(of(json!({ "outcome": "written", "text": TITLE, "usage": usage })), written(Some(used())));
    assert_eq!(of(json!({ "outcome": "written", "text": TITLE })), written(None));
    assert_eq!(of(json!({ "outcome": "unsupported" })), Some(DeepSeekTitleReply::Unsupported));
    assert_eq!(of(json!({ "outcome": "failed", "usage": usage })), Some(DeepSeekTitleReply::Failed { usage: Some(used()) }));
    assert_eq!(of(json!({ "outcome": "failed" })), Some(DeepSeekTitleReply::Failed { usage: None }));
    for refused in [
        json!({ "outcome": "written" }),
        json!({ "outcome": "written", "text": 1 }),
        json!({ "outcome": "written", "text": "x".repeat(16_385) }),
        json!({ "outcome": "written", "text": TITLE, "session": "s" }),
        json!({ "outcome": "unsupported", "text": TITLE }),
        json!({ "outcome": "failed", "usage": { "inputTokens": -1, "outputTokens": 9, "cachedTokens": 8 } }),
        json!({ "outcome": "failed", "usage": { "inputTokens": 1, "outputTokens": 9 } }),
        json!({ "outcome": "other" }),
        json!("written"),
        Value::Null,
    ] {
        assert_eq!(of(refused.clone()), None, "{refused}");
    }
    assert!(DeepSeekTitleReply::of(None).is_err());
}

/// The worker's end of the pipe, and the plugin's played by `answer`.
fn piped(answer: PipeHandler) -> (Rc<DeepSeekAppTools>, NativeAppPipe) {
    let (ours, theirs) = Pipe::pair();
    (Rc::new(DeepSeekAppTools::new(ours.clone(), ours)), NativeAppPipe::new(theirs.clone(), theirs, answer, None))
}

#[test]
fn asks_the_plugin_for_one_title_and_never_without_a_pipe() {
    run(async {
        let asked = Rc::new(RefCell::new(Vec::new()));
        let seen = asked.clone();
        let (tools, _plugin) = piped(Rc::new(move |method, payload, _| {
            seen.borrow_mut().push((method, payload.unwrap()));
            Promise::resolved(Some(json!({ "outcome": "written", "text": TITLE })))
        }));
        let request = |route| DeepSeekTitleRequest { session_id: "s".into(), text: "the excerpts".into(), route };
        let written = DeepSeekTitleReply::Written { text: TITLE.into(), usage: None };
        assert_eq!(tools.write_title(request(route("chat")), &never()).await.unwrap(), written);
        assert_eq!(tools.write_title(request(None), &never()).await.unwrap(), written);
        let routed = json!({ "sessionId": "s", "text": "the excerpts", "route": { "provider": "deepseek", "model": "chat" } });
        let expected = [("write-title".to_owned(), routed), ("write-title".to_owned(), json!({ "sessionId": "s", "text": "the excerpts" }))];
        assert_eq!(*asked.borrow(), expected);
        tools.close();
        assert_eq!(tools.write_title(request(None), &never()).await.unwrap(), DeepSeekTitleReply::Failed { usage: None });
        assert_eq!(asked.borrow().len(), 2);
    });
}

#[test]
fn ends_the_call_inside_the_harness_when_the_caller_stops_waiting() {
    run(async {
        let running = Rc::new(RefCell::new(None::<AbortSignal>));
        let seen = running.clone();
        let (tools, _plugin) = piped(Rc::new(move |_, _, signal: AbortSignal| {
            seen.replace(Some(signal.clone()));
            Promise::start(async move { Err(signal.cancelled().await) })
        }));
        let (stop, asking) = (AbortController::new(), tools.clone());
        let signal = stop.signal();
        let pending = Promise::start(async move {
            let request = DeepSeekTitleRequest { session_id: "loaded".into(), text: "x".into(), route: None };
            asking.write_title(request, &signal).await
        });
        while running.borrow().is_none() {
            tb_js::next_turn().await;
        }
        stop.abort();
        pending.await.unwrap_err();
        let inside = running.borrow().clone().unwrap();
        inside.cancelled().await;
    });
}

type Write = Rc<dyn Fn(DeepSeekTitleRequest, AbortSignal) -> Promise<DeepSeekTitleReply>>;

struct Gateway {
    write: Option<Write>,
    methods: RefCell<Vec<String>>,
}

#[async_trait(?Send)]
impl DeepSeekHarnessGateway for Gateway {
    fn writes_titles(&self) -> bool {
        self.write.is_some()
    }
    async fn write_title(&self, input: DeepSeekTitleRequest, signal: &AbortSignal) -> Res<DeepSeekTitleReply> {
        self.write.as_ref().unwrap()(input, signal.clone()).await
    }
    async fn connect(&self, _: ProtocolHandlers) -> Res {
        Ok(())
    }
    async fn request(&self, method: &str, _: Value, _: Option<&AbortSignal>) -> Res<Value> {
        self.methods.borrow_mut().push(method.to_owned());
        Ok(if method == "host.describe" { json!({ "provider": "deepseek", "model": "host-default" }) } else { json!({}) })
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

fn adapter_with(write: Option<Write>, model: Option<&str>) -> (DeepSeekHarnessAdapter, Rc<Gateway>) {
    let gateway = Rc::new(Gateway { write, methods: RefCell::default() });
    let mut options = DeepSeekHarnessAdapterOptions::new(gateway.clone(), "/workspace");
    options.model = model.map(|model| DeepSeekHarnessModelSelection { provider: Some("deepseek".into()), model: Some(model.into()), reasoning_effort: None });
    (DeepSeekHarnessAdapter::new(options), gateway)
}

fn source(session_id: &str) -> OpenTitleInput {
    OpenTitleInput { source_session_id: session_id.into(), ..OpenTitleInput::default() }
}

fn turn(text: &str, abort_signal: AbortSignal) -> SideMessage {
    SideMessage {
        text: text.into(),
        attachments: Vec::new(),
        app_platform_tools: None,
        turn_instructions: Some("private instructions".into()),
        on_engine_event: event_sink(|_| panic!("a title has no events")),
        abort_signal,
    }
}

fn always(reply: DeepSeekTitleReply) -> Option<Write> {
    Some(Rc::new(move |_, _| Promise::resolved(reply.clone())))
}

#[test]
fn sends_only_the_text_asks_once_and_touches_no_session() {
    run(async {
        let asked = Rc::new(RefCell::new(Vec::new()));
        let write: Write = {
            let asked = asked.clone();
            Rc::new(move |request, _| {
                asked.borrow_mut().push(request);
                Promise::resolved(DeepSeekTitleReply::Written { text: TITLE.into(), usage: Some(used()) })
            })
        };
        let (adapter, gateway) = adapter_with(Some(write.clone()), None);
        assert!(adapter.title_capability());
        let title = adapter.open_title_session(source("session-a")).await.unwrap();
        assert!(title.native_id().starts_with("deepseek-title-") && asked.borrow().is_empty());
        let answered = title.send(turn("the excerpts", never())).await.unwrap();
        assert_eq!((answered.text.as_str(), answered.usage), (TITLE, Some(used())));
        let request = DeepSeekTitleRequest { session_id: "session-a".into(), text: "the excerpts".into(), route: route("host-default") };
        assert_eq!(*asked.borrow(), [request]);
        assert_eq!(message(title.send(turn("another", never())).await), "failed");
        assert_eq!(asked.borrow().len(), 1);
        assert!(gateway.methods.borrow().iter().all(|method| !method.starts_with("session")));

        let (chosen, gateway) = adapter_with(Some(write), Some("bot-model"));
        chosen.open_title_session(source("session-b")).await.unwrap().send(turn("x", never())).await.unwrap();
        assert_eq!(asked.borrow()[1].route, route("bot-model"));
        assert!(gateway.methods.borrow().is_empty());
        adapter.destroy().await.unwrap();
        chosen.destroy().await.unwrap();
    });
}

#[test]
fn reports_a_harness_without_the_call_as_unsupported_and_a_failed_call_with_its_usage() {
    run(async {
        let (missing, gateway) = adapter_with(None, None);
        assert!(!missing.title_capability());
        assert_eq!(message(missing.open_title_session(source("s")).await), "unsupported");
        assert!(gateway.methods.borrow().is_empty());
        let (unsupported, _) = adapter_with(always(DeepSeekTitleReply::Unsupported), None);
        let title = unsupported.open_title_session(source("s")).await.unwrap();
        assert_eq!(message(title.send(turn("x", never())).await), "unsupported");
        let (failed, _) = adapter_with(always(DeepSeekTitleReply::Failed { usage: Some(used()) }), None);
        let title = failed.open_title_session(source("s")).await.unwrap();
        let error = title.send(turn("x", never())).await.unwrap_err();
        assert_eq!((error.message(), failed_turn_usage(&error)), ("failed", Some(used())));
    });
}

#[test]
fn is_ended_by_dispose_by_the_turns_signal_and_by_the_adapter_going_away() {
    run(async {
        let ended = Rc::new(Cell::new(0));
        let write: Write = {
            let ended = ended.clone();
            Rc::new(move |_, signal| {
                let ended = ended.clone();
                Promise::start(async move {
                    signal.cancelled().await;
                    ended.set(ended.get() + 1);
                    bail!("cancelled")
                })
            })
        };
        let (adapter, _) = adapter_with(Some(write), None);
        let (stop, mut titles) = (AbortController::new(), Vec::<Rc<dyn SideSession>>::new());
        for _ in 0..3 {
            titles.push(adapter.open_title_session(source("s")).await.unwrap());
        }
        let send = |index: usize, signal: AbortSignal| {
            let title = titles[index].clone();
            Promise::start(async move { title.send(turn("x", signal)).await.map(drop) })
        };
        let sent = [send(0, never()), send(1, stop.signal()), send(2, never())];
        titles[0].dispose().await.unwrap();
        assert_eq!(message(sent[0].clone().await), "cancelled");
        assert!(!sent[1].is_settled() && !sent[2].is_settled());
        stop.abort();
        assert_eq!(message(sent[1].clone().await), "cancelled");
        assert!(!sent[2].is_settled());
        adapter.destroy().await.unwrap();
        assert_eq!(message(sent[2].clone().await), "cancelled");
        assert_eq!(ended.get(), 3);
        assert_eq!(message(titles[0].send(turn("x", never())).await), "failed");
        adapter.open_title_session(source("s")).await.err().unwrap();
    });
}
