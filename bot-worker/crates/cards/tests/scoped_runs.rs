//! The cards of sub-agents and background reviews: recorded sequences of the
//! original presenter (`bot-worker/vectors/cards-scoped.ts`) and
//! `tests/scoped-run-presentation.test.ts`.
mod common;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use async_trait::async_trait;
use common::{advance, card_text, digest, event, locale, paused, same, sorted, text, vectors};
use tb_cards::scoped_run_presentation::*;
use tb_core_api::{Card, Channel, CoreChannel, MessageId, SendInput, SendOptions};
use tb_engine_api::{EngineStreamEvent, Locale};
use tb_js::json::{Map, Value, ValueExt, json, stringify};
use tb_js::promise::LocalFuture;
use tb_js::{JsError, Promise, Res, time};
use tb_media::message_normalizer::ChatMode;

#[derive(Default)]
struct TestChannel {
    calls: RefCell<Vec<Value>>,
    cards: RefCell<Vec<Card>>,
    groups: RefCell<Vec<String>>,
    runs: RefCell<Vec<String>>,
    failing: Cell<bool>,
    /// The Hub cannot show live cards of background work.
    old_hub: Cell<bool>,
    sent: Cell<usize>,
    started: Cell<i64>,
    /// How long a send takes.
    delay_ms: Cell<u64>,
}

fn index(list: &RefCell<Vec<String>>, id: &str) -> String {
    let mut list = list.borrow_mut();
    let at = list.iter().position(|known| known == id).unwrap_or_else(|| {
        list.push(id.to_owned());
        list.len() - 1
    });
    format!("#{at}")
}

impl TestChannel {
    fn show(&self, card: &Card) -> String {
        let mut card = card.clone();
        if let Some(group) = card.body.get_mut("appScopedGroup") {
            group["groupId"] = index(&self.groups, text(group, "groupId")).into();
        }
        if let Some(run) = &mut card.run {
            run.summary.id = index(&self.runs, &run.summary.id);
        }
        self.cards.borrow_mut().push(card.clone());
        digest(&card_text(&card, self.started.get(), 1_800_000_000_000))
    }

    fn outcome<T>(&self, value: T) -> Res<T> {
        if self.failing.get() { Err(JsError::new("offline")) } else { Ok(value) }
    }

    fn count(&self, kind: &str) -> usize {
        self.calls.borrow().iter().filter(|call| call[0] == kind).count()
    }
}

#[async_trait(?Send)]
impl CoreChannel for TestChannel {
    async fn send(&self, to: &str, input: SendInput, options: SendOptions) -> Res<MessageId> {
        let SendInput::Card(card) = input else { panic!("not a card") };
        let mut shown = Map::new();
        if let Some(reply_to) = options.reply_to {
            shown.insert("replyTo".into(), reply_to.into());
            shown.insert("replyInThread".into(), options.reply_in_thread.into());
        }
        let card = self.show(&card);
        self.calls.borrow_mut().push(json!(["send", to, shown, card, self.failing.get()]));
        if self.delay_ms.get() > 0 {
            time::sleep(self.delay_ms.get()).await;
        }
        let id = self.sent.get();
        self.outcome(())?;
        self.sent.set(id + 1);
        Ok(format!("m{id}"))
    }

    async fn update_card(&self, message_id: &str, card: Card, _run_plan_refresh: bool) -> Res {
        let card = self.show(&card);
        self.calls.borrow_mut().push(json!(["update", message_id, card, self.failing.get()]));
        self.outcome(())
    }

    async fn recall_message(&self, _message_id: &str) -> Res {
        unreachable!()
    }
    fn supports_scoped_run_presentation(&self) -> bool {
        !self.old_hub.get()
    }
    async fn add_reaction(&self, _message_id: &str, _emoji_type: &str) -> Res<String> {
        unreachable!()
    }
    async fn remove_reaction(&self, _message_id: &str, _reaction_id: &str) -> Res {
        unreachable!()
    }
    async fn remove_reaction_by_emoji(&self, _message_id: &str, _emoji_type: &str) -> Res<bool> {
        unreachable!()
    }
    async fn get_chat_mode(&self, _chat_id: &str) -> Res<ChatMode> {
        unreachable!()
    }
    async fn download_resource(&self, _file_key: &str) -> Res<bytes::Bytes> {
        unreachable!()
    }
}

struct RunCard {
    channel: Rc<TestChannel>,
    finished: bool,
}

impl Foreground for RunCard {
    fn apply(&self, event: EngineStreamEvent) -> LocalFuture<'static, Res> {
        let EngineStreamEvent::Scoped(scoped) = event else { unreachable!() };
        self.channel.calls.borrow_mut().push(json!(["foreground", scoped.scope.id]));
        Box::pin(async { Ok(()) })
    }
    fn is_finished(&self) -> bool {
        self.finished
    }
}

fn presenter(channel: &Rc<TestChannel>, conversation: &str, reply_to: Option<&str>, thread: bool, locale: Locale) -> Rc<ScopedRunPresentation> {
    Rc::new(create_scoped_run_presentation(ScopedRunContext {
        channel: channel.clone(),
        chat_id: "chat-a".into(),
        conversation_key: conversation.into(),
        reply_to: reply_to.map(str::to_owned),
        reply_in_thread: thread,
        locale,
    }))
}

fn apply(made: &Rc<ScopedRunPresentation>, event: EngineStreamEvent, options: ScopedRunOptions) -> Promise<Value> {
    let made = made.clone();
    Promise::start(async move { Ok(json!(made.apply(&event, options).await?)) })
}

fn finish(channel: &Rc<TestChannel>, conversation: &'static str, reply_to: Option<String>, event: EngineStreamEvent, confirmed: bool) -> Promise<Value> {
    let channel: Channel = channel.clone();
    let EngineStreamEvent::TaskNotification(event) = event else { panic!("not a notification") };
    Promise::start(async move { Ok(json!(finish_scoped_run_presentation(&channel, conversation, reply_to.as_deref(), &event, confirmed).await)) })
}

fn expand(value: &mut Value) {
    match value {
        Value::Array(items) => items.iter_mut().for_each(expand),
        Value::Object(map) => map.values_mut().for_each(expand),
        Value::String(text) if text.contains("@long") => *text = text.replace("@long", &"长".repeat(13_000)),
        _ => {}
    }
}

/// Which of two different messages is updated first within one step is chance;
/// the order of the updates of one message is not.
fn by_message(calls: &[Value]) -> String {
    let mut calls = calls.to_vec();
    calls.sort_by_key(|call| if call[0] == "update" { text_of(&call[1]) } else { String::new() });
    stringify(&sorted(&json!(calls)))
}

fn text_of(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

#[test]
fn recorded_sequences_match() {
    paused(async {
        let mut vectors = vectors("cards-scoped");
        expand(&mut vectors);
        let mut sent = 0;
        for (number, run) in vectors.arr_prop("runs").unwrap().iter().enumerate() {
            let channel = Rc::new(TestChannel::default());
            channel.started.set(time::now_ms());
            channel.old_hub.set(run["oldHub"] == true);
            let replies: Vec<_> = run.arr_prop("presenters").unwrap().iter().map(|one| one.str_prop("replyTo").map(str::to_owned)).collect();
            let made: Vec<_> = (run.arr_prop("presenters").unwrap().iter())
                .map(|one| presenter(&channel, "lark:chat-a", one.str_prop("replyTo"), one.bool_prop("replyInThread").unwrap(), locale(run)))
                .collect();
            let (calls, results) = (run.arr_prop("calls").unwrap(), run.arr_prop("results").unwrap());
            let mut from = 0;
            for (at, batch) in run.arr_prop("batches").unwrap().iter().enumerate() {
                let started: Vec<_> = (batch.as_array().unwrap().iter())
                    .map(|op| {
                        let presenter = op.i64_prop("presenter").unwrap_or(0) as usize;
                        match text(op, "op") {
                            "ended" => {
                                made[presenter].mark_foreground_ended();
                                Promise::resolved(json!("ended"))
                            }
                            "fail" => {
                                channel.failing.set(op.bool_prop("on").unwrap());
                                Promise::resolved(json!("fail"))
                            }
                            "finish" => finish(&channel, "lark:chat-a", replies[presenter].clone(), event(&op["event"]), op["confirmed"] == true),
                            _ => {
                                let card = RunCard { channel: channel.clone(), finished: op.bool_prop("finished") == Some(true) };
                                let options = ScopedRunOptions {
                                    foreground: (op.bool_prop("foreground") == Some(true)).then(|| Rc::new(card) as Rc<dyn Foreground>),
                                    foreground_inactive: op.bool_prop("active") == Some(false),
                                };
                                apply(&made[presenter], event(&op["event"]), options)
                            }
                        }
                    })
                    .collect();
                advance(130).await;
                let mut returned = Vec::new();
                for one in started {
                    returned.push(one.await.unwrap());
                }
                let context = format!("run {number}, batch {at} {}", stringify(batch).chars().take(1500).collect::<String>());
                same(&stringify(&json!(returned)), &stringify(&results[at]), &context);
                let length = calls[from..].iter().position(|call| call == "—").unwrap();
                let actual = std::mem::take(&mut *channel.calls.borrow_mut());
                sent += actual.len();
                same(&by_message(&actual), &by_message(&calls[from..from + length]), &context);
                from += length + 1;
            }
        }
        println!("{sent} calls");
        assert!(sent > 300);
    });
}

const CHAT: &str = "lark:chat-a";

fn scoped(scope: Value, inner: Value) -> EngineStreamEvent {
    event(&json!({ "type": "scoped", "scope": scope, "origin": "bound", "event": inner }))
}

fn root() -> Value {
    json!({ "id": "review-a", "kind": "background", "label": "Verify the report" })
}

fn child(id: &str) -> Value {
    json!({ "id": id, "kind": "subagent" })
}

struct Fixture {
    channel: Rc<TestChannel>,
    presenter: Rc<ScopedRunPresentation>,
}

impl Fixture {
    fn new() -> Self {
        let channel = Rc::new(TestChannel::default());
        channel.started.set(time::now_ms());
        let presenter = presenter(&channel, CHAT, Some("request-a"), false, Locale::En);
        Self { channel, presenter }
    }

    async fn apply(&self, event: EngineStreamEvent) {
        assert_eq!(apply(&self.presenter, event, ScopedRunOptions::default()).await.unwrap(), true);
    }

    async fn root(&self, inner: Value) {
        self.apply(scoped(root(), inner)).await;
    }

    async fn attached(&self, scope: Value, inner: Value) {
        let foreground: Rc<dyn Foreground> = Rc::new(RunCard { channel: self.channel.clone(), finished: false });
        let options = ScopedRunOptions { foreground: Some(foreground), ..ScopedRunOptions::default() };
        apply(&self.presenter, scoped(scope, inner), options).await.unwrap();
    }

    fn finish(&self, extra: Value) -> Promise<Value> {
        self.finish_with(extra, true)
    }

    fn finish_with(&self, extra: Value, confirmed: bool) -> Promise<Value> {
        let mut notice =
            json!({ "type": "task_notification", "scopeId": "review-a", "origin": "bound", "status": "completed", "text": "Final verified report" });
        notice.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        notice.as_object_mut().unwrap().retain(|_, value| !value.is_null());
        finish(&self.channel, CHAT, Some("request-a".into()), event(&notice), confirmed)
    }

    /// The card a message shows now.
    fn card(&self) -> Card {
        self.channel.cards.borrow().last().expect("a card").clone()
    }

    fn phase(&self) -> String {
        json!(self.card().run.unwrap().summary.phase).as_str().unwrap().to_owned()
    }

    fn shown(&self) -> String {
        self.channel.cards.borrow().iter().map(|card| card_text(card, i64::MAX, 0)).collect()
    }
}

#[test]
fn concurrent_events_share_one_card_with_the_final_report() {
    paused(async {
        let f = Fixture::new();
        f.channel.delay_ms.set(20);
        let one = |inner: Value| apply(&f.presenter, scoped(root(), inner), ScopedRunOptions::default());
        let started = [
            one(json!({ "type": "tool_use", "toolName": "Read", "toolUseId": "same", "toolInput": { "file_path": "report.md" } })),
            one(json!({ "type": "assistant_text", "text": "Verification ", "delta": true })),
            one(json!({ "type": "tool_result", "toolUseId": "same", "output": "Verified", "exitCode": 0 })),
            one(json!({ "type": "scope_status", "status": "done" })),
        ];
        let last = f.finish(json!({}));
        for one in started {
            one.await.unwrap();
        }
        assert_eq!(last.await.unwrap(), true);
        assert_eq!(f.channel.count("send"), 1);
        assert_eq!(f.channel.calls.borrow()[0][2]["replyTo"], "request-a");
        let card = f.card();
        let run = card.run.unwrap();
        assert!(run.background);
        assert_eq!(f.phase(), "done");
        assert_eq!(stringify(&card.body["appScopedTask"]), r#"{"version":1,"label":"Verify the report","kind":"background"}"#);
        let tool = run.entries.iter().find(|entry| entry.call_id.as_deref() == Some("same")).unwrap();
        assert_eq!((json!(tool.status), tool.output.as_deref()), (json!("done"), Some("Verified")));
        assert_eq!(tool.scope.as_ref().unwrap().id, "review-a");
        assert!(f.shown().contains("Final verified report") && !f.shown().contains(r#""cctb_lark":"stop""#));
        let before = f.channel.calls.borrow().len();
        f.root(json!({ "type": "assistant_text", "text": "STALE" })).await;
        advance(1000).await;
        assert_eq!(f.channel.calls.borrow().len(), before);
    });
}

#[test]
fn progress_is_collected_for_100_ms_and_a_seal_waits_for_the_report() {
    paused(async {
        let f = Fixture::new();
        f.root(json!({ "type": "scope_status", "status": "running" })).await;
        f.root(json!({ "type": "assistant_text", "text": "First ", "delta": true })).await;
        f.root(json!({ "type": "assistant_text", "text": "sentence.", "delta": true })).await;
        advance(99).await;
        assert_eq!(f.channel.count("update"), 0);
        advance(1).await;
        assert_eq!(f.channel.count("update"), 1);
        assert!(stringify(&f.card().body).contains("First sentence."));
        f.root(json!({ "type": "scope_status", "status": "done" })).await;
        assert_eq!(f.phase(), "delivering");
        assert_eq!(f.card().run.unwrap().summary.ended_at, None);
        f.finish(json!({})).await.unwrap();
        assert_eq!(f.phase(), "done");
        let count = f.channel.count("update");
        advance(1000).await;
        assert_eq!(f.channel.count("update"), count);
    });
}

#[test]
fn nothing_enters_after_the_final_report_was_requested() {
    paused(async {
        let f = Fixture::new();
        f.channel.delay_ms.set(50);
        let started = apply(&f.presenter, scoped(root(), json!({ "type": "assistant_text", "text": "Initial progress" })), ScopedRunOptions::default());
        let last = f.finish(json!({}));
        f.root(json!({ "type": "assistant_text", "text": "STALE PENDING DELTA", "delta": true })).await;
        started.await.unwrap();
        assert_eq!(last.await.unwrap(), true);
        advance(1000).await;
        assert_eq!((f.channel.count("send"), f.channel.count("update")), (1, 1));
        assert!(f.shown().contains("Final verified report") && !f.shown().contains("STALE PENDING DELTA"));
    });
}

#[test]
fn another_callback_or_conversation_never_adopts_a_scope() {
    paused(async {
        let f = Fixture::new();
        let say = |text: &str| scoped(root(), json!({ "type": "assistant_text", "text": text }));
        f.apply(say("Owner A")).await;
        let other = presenter(&f.channel, CHAT, Some("request-b"), false, Locale::En);
        apply(&other, say("WRONG OWNER"), ScopedRunOptions::default()).await.unwrap();
        let wrong = event(&json!({ "type": "task_notification", "scopeId": "review-a", "origin": "bound", "text": "WRONG FINAL" }));
        assert_eq!(finish(&f.channel, CHAT, Some("request-b".into()), wrong, true).await.unwrap(), false);
        let elsewhere = presenter(&f.channel, "lark:chat-b", Some("request-b"), false, Locale::En);
        apply(&elsewhere, say("Separate conversation"), ScopedRunOptions::default()).await.unwrap();
        apply(&elsewhere, scoped(root(), json!({ "type": "scope_status", "status": "stopped" })), ScopedRunOptions::default()).await.unwrap();
        f.finish(json!({})).await.unwrap();
        assert_eq!(f.channel.count("send"), 2);
        assert!(!f.shown().contains("WRONG"));
    });
}

#[test]
fn hidden_results_close_a_shown_card_quietly_and_never_create_one() {
    paused(async {
        let f = Fixture::new();
        let mut unattributed = json!({ "type": "scoped", "scope": root(), "event": { "type": "tool_use", "toolName": "Read", "toolUseId": "r" } });
        unattributed["origin"] = "unattributed".into();
        f.apply(event(&unattributed)).await;
        assert_eq!(stringify(&f.channel.calls.borrow()[0][2]), "{}");
        let hidden = json!({ "type": "task_notification", "scopeId": "review-a", "origin": "unattributed", "suppressUserDelivery": true, "text": "HIDDEN ENGINE SUMMARY" });
        assert_eq!(finish(&f.channel, CHAT, None, event(&hidden), true).await.unwrap(), true);
        assert_eq!(f.phase(), "partial");
        assert!(f.channel.count("send") == 1 && !f.shown().contains("HIDDEN"));

        let f = Fixture::new();
        let empty = json!({ "suppressUserDelivery": true, "reason": "no_result", "text": "HIDDEN" });
        assert_eq!(f.finish(empty.clone()).await.unwrap(), false);
        assert_eq!(f.channel.count("send"), 0);
        f.root(json!({ "type": "tool_use", "toolName": "Read", "toolUseId": "r" })).await;
        f.root(json!({ "type": "scope_status", "status": "done" })).await;
        assert_eq!(f.finish(empty).await.unwrap(), true);
        assert_eq!((f.channel.count("send"), f.phase().as_str()), (1, "done"));
        assert!(f.shown().contains("No separate reply was generated") && !f.shown().contains("HIDDEN"));
    });
}

#[test]
fn success_needs_a_delivered_card_and_confirmed_files() {
    paused(async {
        let f = Fixture::new();
        f.root(json!({ "type": "assistant_text", "text": "Working" })).await;
        f.channel.failing.set(true);
        assert_eq!(f.finish(json!({})).await.unwrap(), false);
        let g = Fixture::new();
        g.root(json!({ "type": "assistant_text", "text": "Working" })).await;
        assert_eq!(g.finish_with(json!({}), false).await.unwrap(), true);
        assert_eq!(g.phase(), "partial");
        assert_eq!(g.card().body["appBackgroundTask"]["delivery"], "unconfirmed");
    });
}

#[test]
fn nested_scopes_do_not_change_the_phase_of_the_root() {
    paused(async {
        let f = Fixture::new();
        f.root(json!({ "type": "tool_use", "toolName": "Read", "toolUseId": "root_tool" })).await;
        let nested = |inner: Value| {
            let scope = json!({ "id": "nested_child", "kind": "subagent", "parentId": "review-a" });
            event(&json!({ "type": "scoped", "scope": scope, "rootScope": root(), "origin": "bound", "event": inner }))
        };
        f.apply(nested(json!({ "type": "permission_request", "toolName": "AskUserQuestion", "toolUseId": "child_question" }))).await;
        f.apply(nested(json!({ "type": "scope_status", "status": "done" }))).await;
        advance(100).await;
        let summary = f.card().run.unwrap().summary;
        assert_eq!((f.phase().as_str(), summary.count, summary.current.unwrap().name.as_deref()), ("working", 1, Some("Read")));
        f.finish(json!({ "status": "cancelled" })).await.unwrap();
        assert_eq!(f.phase(), "stopped");
    });
}

#[test]
fn a_subagent_ends_with_its_own_status() {
    paused(async {
        let f = Fixture::new();
        for (inner, phase) in [
            (json!({ "type": "tool_use", "toolName": "Read", "toolUseId": "r" }), "working"),
            (json!({ "type": "result", "text": "The child could not finish" }), "delivering"),
            (json!({ "type": "scope_status", "status": "error" }), "error"),
        ] {
            f.apply(scoped(child("failed_child"), inner)).await;
            assert_eq!(f.phase(), phase);
        }
        assert!(!f.shown().contains("Subagent execution has finished"));
    });
}

#[test]
fn only_a_confirmed_status_is_claimed() {
    paused(async {
        for (status, reason, phase) in [
            (None, None, "partial"),
            (Some("running"), None, "partial"),
            (Some("unrecognized"), None, "partial"),
            (Some("completed"), None, "done"),
            (Some("done"), None, "done"),
            (Some("success"), None, "done"),
            (Some("failed"), None, "error"),
            (Some("killed"), None, "stopped"),
            (Some("cancelled"), None, "stopped"),
            (None, Some("engine_exit"), "stopped"),
            (Some("completed"), Some("engine_exit"), "stopped"),
        ] {
            let f = Fixture::new();
            f.root(json!({ "type": "scope_status", "status": "running" })).await;
            assert_eq!(f.finish(json!({ "status": status, "reason": reason })).await.unwrap(), true);
            assert_eq!(f.phase(), phase, "{status:?} {reason:?}");
            assert_eq!(stringify(&f.card().body).contains("Background task completed"), phase == "done");
        }
    });
}

#[test]
fn thirty_two_live_roots_are_kept_and_later_ones_only_reach_the_run_card() {
    paused(async {
        let f = Fixture::new();
        let review = |id: &str| json!({ "id": id, "kind": "background", "label": "Verify the report" });
        for index in 0..32 {
            let scope = if index == 0 { root() } else { review(&format!("live_{index}")) };
            f.apply(scoped(scope, json!({ "type": "tool_use", "toolName": "Read", "toolUseId": format!("r{index}") }))).await;
            assert_eq!(f.phase(), "working");
        }
        f.apply(scoped(review("overflow"), json!({ "type": "assistant_text", "text": "Too many independent cards" }))).await;
        assert_eq!(f.channel.count("send"), 32);
        for inner in [
            json!({ "type": "tool_use", "toolName": "Read", "toolUseId": "child_read" }),
            json!({ "type": "tool_result", "toolUseId": "child_read", "output": "Child receipt" }),
            json!({ "type": "scope_status", "status": "done" }),
        ] {
            f.attached(child("unretained_child"), inner).await;
        }
        assert_eq!(f.channel.count("foreground"), 3);
        f.root(json!({ "type": "tool_result", "toolUseId": "r0", "output": "Original root stayed live" })).await;
        f.root(json!({ "type": "scope_status", "status": "done" })).await;
        f.apply(scoped(review("still_overflow"), json!({ "type": "scope_status", "status": "running" }))).await;
        assert_eq!(f.channel.count("send"), 32, "delivering still owns its slot");
        f.finish(json!({})).await.unwrap();
        let run = f.card().run.unwrap();
        let tool = run.entries.iter().find(|entry| entry.call_id.as_deref() == Some("r0")).unwrap();
        assert_eq!((json!(tool.status), tool.output.as_deref()), (json!("done"), Some("Original root stayed live")));
        f.apply(scoped(review("after_completion"), json!({ "type": "scope_status", "status": "running" }))).await;
        assert_eq!(f.channel.count("send"), 33, "only completed roots are reclaimable");
    });
}

#[test]
fn attached_subagents_free_their_slot_and_a_lone_one_is_no_background_task() {
    paused(async {
        let f = Fixture::new();
        let (tool, done) = (json!({ "type": "tool_use", "toolName": "Read", "toolUseId": "r" }), json!({ "type": "scope_status", "status": "done" }));
        for index in 0..40 {
            f.attached(child(&format!("attached_{index}")), tool.clone()).await;
            f.attached(child(&format!("attached_{index}")), done.clone()).await;
        }
        assert_eq!((f.channel.count("foreground"), f.channel.count("send")), (80, 0));
        f.apply(scoped(child("standalone_foreground"), tool)).await;
        f.apply(scoped(child("standalone_foreground"), done)).await;
        assert_eq!(f.channel.count("send"), 1);
        let (card, shown) = (f.card(), stringify(&f.card().body));
        assert!(card.body.prop("appBackgroundTask").is_none());
        assert!(shown.contains("Subagent process") && !shown.contains("Background task"));
        assert!(card.run.unwrap().background, "remains read-only");
    });
}

#[test]
fn a_detached_subagent_brings_what_it_did_during_the_turn() {
    paused(async {
        let f = Fixture::new();
        f.attached(child("child-a"), json!({ "type": "tool_use", "toolName": "Read", "toolUseId": "child-read" })).await;
        f.attached(child("child-a"), json!({ "type": "thinking", "text": "Public child thought" })).await;
        assert_eq!(f.channel.count("send"), 0);
        f.presenter.mark_foreground_ended();
        f.attached(child("child-a"), json!({ "type": "tool_result", "toolUseId": "child-read", "output": "Late child receipt" })).await;
        f.attached(child("child-a"), json!({ "type": "scope_status", "status": "done" })).await;
        assert_eq!((f.channel.count("foreground"), f.channel.count("send")), (2, 1));
        let run = f.card().run.unwrap();
        assert!(run.entries.iter().any(|entry| entry.text.as_deref() == Some("Public child thought")));
        assert!(run.entries.iter().any(|entry| entry.output.as_deref() == Some("Late child receipt")));
        assert_eq!(f.phase(), "done");
        assert!(stringify(&f.card().body).contains("Subagent execution has finished"));
    });
}
