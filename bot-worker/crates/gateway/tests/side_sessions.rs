//! `tests/core-side-sessions.test.ts` and `tests/core-side-attachments.test.ts`.
mod calls_support;
mod support;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use async_trait::async_trait;
use bytes::Bytes;
use calls_support::{FakeSide, Temp, answer, settle};
use support::{message, run, until};
use tb_engine_api::{AdapterResponse, AdapterUsage, AppPlatformTools, EngineStreamEvent, SideAttachment, SideAttachments, SideMessage, SideSession, TextEvent};
use tb_gateway::side_attachments::{
    ByteStream, MaterializeInput, SIDE_INLINE_TEXT_LIMIT, SideAttachmentDownload, materialize_side_attachments, release_side_attachments,
    sweep_side_attachments,
};
use tb_gateway::side_sessions::{
    AskAttachments, CoreSideSessions, PublishDelivery, SIDE_HANDLE_ATTACHMENT_BYTES, SideAttachmentRef, SideHost, SideScope, side_session_error,
};
use tb_js::json::ValueExt;
use tb_js::promise::LocalFuture;
use tb_js::{AbortController, AbortSignal, Deferred, JsError, Promise, Res, Value, hash, json, time};
use tb_protocol::side::{SIDE_ANSWER_LIMIT, SIDE_ATTACHMENT_IMAGE_BYTES, SIDE_LEASE_MS};

const ANY: SideAttachments = SideAttachments { images: true, any_file: true, paths: true };
const TEXT_ONLY: SideAttachments = SideAttachments { images: false, any_file: false, paths: false };
const MB: u64 = 1024 * 1024;

type Open = Rc<dyn Fn() -> LocalFuture<'static, Res<Rc<dyn SideSession>>>>;
type Prepare = Rc<dyn Fn(Vec<SideAttachmentRef>, AbortSignal) -> LocalFuture<'static, Res<Vec<SideAttachment>>>>;

/// The host of a fixture with everything it was asked for.
struct Host {
    side: Rc<FakeSide>,
    open: RefCell<Option<Open>>,
    before_ask: RefCell<Option<JsError>>,
    prepare: RefCell<Option<Prepare>>,
    delivery: bool,
    opened: RefCell<Vec<String>>,
    records: RefCell<Vec<(Option<AdapterUsage>, &'static str)>>,
    receivers: RefCell<Vec<PublishDelivery>>,
    prepared: RefCell<Vec<(String, String, Vec<SideAttachmentRef>)>>,
    released: RefCell<Vec<(String, Option<String>)>>,
    release_fails: Cell<bool>,
    /// `dispose` and `release` in the order they happened.
    order: Rc<RefCell<Vec<&'static str>>>,
}

fn tools() -> AppPlatformTools {
    AppPlatformTools {
        background_artifact_signal: None,
        codex_background_artifacts: None,
        definitions: Rc::default(),
        instructions: "Files go to this side.".into(),
        turn_instructions: None,
        execution_instructions: None,
        is_registered: Rc::new(|_| Box::pin(async { Ok(true) })),
        for_session: None,
        register: Rc::new(|_| Box::pin(async { Ok(()) })),
        call: Rc::new(|_| unreachable!()),
    }
}

#[async_trait(?Send)]
impl SideHost for Host {
    async fn open(&self, _: Rc<SideScope>, _: AbortSignal, tools: &str) -> Res<Rc<dyn SideSession>> {
        self.opened.borrow_mut().push(tools.to_owned());
        let open = self.open.borrow().clone();
        match open {
            Some(open) => open().await,
            None => Ok(self.side.clone()),
        }
    }
    async fn before_ask(&self, _: Rc<SideScope>) -> Res {
        self.before_ask.borrow().clone().map_or(Ok(()), Err)
    }
    async fn record(&self, _: Rc<SideScope>, usage: Option<AdapterUsage>, outcome: &'static str) -> Res {
        self.records.borrow_mut().push((usage, outcome));
        Ok(())
    }
    async fn delivery_tools(&self, _: Rc<SideScope>, _: &str, _: &str, _: AbortSignal, publish: PublishDelivery) -> Res<Option<AppPlatformTools>> {
        self.receivers.borrow_mut().push(publish);
        Ok(self.delivery.then(tools))
    }
    fn takes_attachments(&self) -> bool {
        self.prepare.borrow().is_some()
    }
    async fn prepare_attachments(
        &self,
        _: Rc<SideScope>,
        side: &str,
        request: &str,
        refs: Vec<SideAttachmentRef>,
        signal: AbortSignal,
    ) -> Res<Vec<SideAttachment>> {
        self.prepared.borrow_mut().push((side.to_owned(), request.to_owned(), refs.clone()));
        let prepare = self.prepare.borrow().clone().unwrap();
        prepare(refs, signal).await
    }
    async fn release_attachments(&self, side: &str, request: Option<&str>) -> Res {
        self.order.borrow_mut().push("release");
        self.released.borrow_mut().push((side.to_owned(), request.map(str::to_owned)));
        if self.release_fails.get() { Err(JsError::new("EPERM")) } else { Ok(()) }
    }
}

struct Fixture {
    host: Rc<Host>,
    sessions: CoreSideSessions,
    now: Rc<Cell<i64>>,
}

fn scope() -> SideScope {
    SideScope { user_id: "owner".into(), device_id: "desktop".into(), conversation_id: "main".into() }
}

fn capability(tools: &str) -> Value {
    json!({ "supported": true, "concurrent": true, "liveContext": false, "tools": tools })
}

fn usage() -> AdapterUsage {
    serde_json::from_value(json!({ "inputTokens": 5, "outputTokens": 3 })).unwrap()
}

fn echo(input: SideMessage) -> LocalFuture<'static, Res<AdapterResponse>> {
    Box::pin(async move { Ok(AdapterResponse { usage: Some(usage()), ..answer(format!("answer:{}", input.text)) }) })
}

impl Fixture {
    fn new() -> Self {
        Self::with(echo, false)
    }

    fn with(send: impl Fn(SideMessage) -> LocalFuture<'static, Res<AdapterResponse>> + 'static, delivery: bool) -> Self {
        let order: Rc<RefCell<Vec<&'static str>>> = Rc::default();
        let (side, disposing) = (FakeSide::new(send), order.clone());
        side.on_dispose(move || {
            disposing.borrow_mut().push("dispose");
            Box::pin(async { Ok(()) })
        });
        let host = Rc::new(Host {
            side,
            open: RefCell::default(),
            before_ask: RefCell::default(),
            prepare: RefCell::default(),
            delivery,
            opened: RefCell::default(),
            records: RefCell::default(),
            receivers: RefCell::default(),
            prepared: RefCell::default(),
            released: RefCell::default(),
            release_fails: Cell::new(false),
            order,
        });
        let now = Rc::new(Cell::new(1_000));
        let clock = now.clone();
        Self { sessions: CoreSideSessions::with_clock(host.clone(), Rc::new(move || clock.get())), host, now }
    }

    /// With attachments, prepared by `prepare`.
    fn attaching(prepare: impl Fn(Vec<SideAttachmentRef>, AbortSignal) -> LocalFuture<'static, Res<Vec<SideAttachment>>> + 'static) -> Self {
        let fixture = Self::new();
        fixture.host.prepare.replace(Some(Rc::new(prepare)));
        fixture
    }

    fn open(&self, request: &str) -> String {
        self.sessions.open(&scope(), request, capability("read-only")).unwrap()["view"]["id"].as_str().unwrap().to_owned()
    }

    async fn start(&self, request: &str) -> String {
        let id = self.open(request);
        self.finished(&id).await;
        id
    }

    fn view(&self, id: &str) -> Value {
        self.sessions.read(&scope(), id, None).unwrap()["view"].clone()
    }

    async fn finished(&self, id: &str) -> Value {
        until("idle", || self.view(id)["phase"] == "idle").await;
        self.view(id)
    }

    fn ask(&self, id: &str, request: &str, text: &str) -> Res<Value> {
        self.sessions.ask(&scope(), id, request, text, AskAttachments::default())
    }

    fn attach(&self, id: &str, request: &str, text: &str, refs: &[SideAttachmentRef], support: Option<SideAttachments>) -> Res<Value> {
        self.sessions.ask(&scope(), id, request, text, AskAttachments { refs: refs.to_vec(), support })
    }

    fn code(&self, id: &str) -> String {
        message(&self.sessions.read(&scope(), id, None).unwrap_err()).to_owned()
    }
}

/// An `open` that waits for the test.
fn late_open(fixture: &Fixture) -> Deferred<()> {
    let (gate, side) = (Deferred::new(), fixture.host.side.clone());
    let waiting = gate.clone();
    fixture.host.open.replace(Some(Rc::new(move || {
        let (waiting, side) = (waiting.promise(), side.clone());
        Box::pin(async move {
            waiting.await?;
            Ok(side as Rc<dyn SideSession>)
        })
    })));
    gate
}

fn delivery(id: &str) -> Value {
    json!({ "id": id, "attachments": [{ "type": "image", "attachmentId": format!("att_{id}"), "title": "image" }] })
}

#[test]
fn binds_delivery_to_one_exchange_and_leaves_legacy_sides_unchanged() {
    run(async {
        let fixture = Fixture::with(echo, true);
        let capability = json!({ "supported": true, "concurrent": true, "liveContext": false, "tools": "inherited", "delivery": true });
        let opened = fixture.sessions.open(&scope(), "modern", capability).unwrap();
        let id = opened["view"]["id"].as_str().unwrap().to_owned();
        fixture.finished(&id).await;
        // The engine publishes while it answers.
        let host = Rc::downgrade(&fixture.host);
        fixture.host.side.send.replace(Rc::new(move |input| {
            if input.app_platform_tools.is_some() {
                let receiver = host.upgrade().unwrap().receivers.borrow().last().unwrap().clone();
                receiver(delivery("one")).unwrap();
            }
            Box::pin(async { Ok(answer("answer")) })
        }));
        fixture.ask(&id, "one", "send image").unwrap();
        let view = fixture.finished(&id).await;
        assert_eq!(view["exchanges"][0]["deliveries"], json!([delivery("one")]));
        let sent = fixture.host.side.sent.borrow()[0].clone();
        assert_eq!(sent.app_platform_tools.unwrap().instructions, "Files go to this side.");
        let late = fixture.host.receivers.borrow()[0].clone();
        assert!(late(delivery("two")).is_err());
        assert_eq!(fixture.view(&id)["exchanges"][0]["deliveries"].as_array().unwrap().len(), 1);
        fixture.sessions.close(&scope(), &id).await.unwrap();
        let legacy = fixture.start("legacy").await;
        fixture.ask(&legacy, "two", "explain").unwrap();
        assert!(fixture.finished(&legacy).await["exchanges"][0].prop("deliveries").is_none());
        assert_eq!(fixture.host.receivers.borrow().len(), 1);
    });
}

#[test]
fn keeps_tool_access_on_the_handle() {
    run(async {
        let fixture = Fixture::new();
        let opened = fixture.sessions.open(&scope(), "tools", capability("inherited")).unwrap();
        let id = opened["view"]["id"].as_str().unwrap().to_owned();
        fixture.finished(&id).await;
        assert_eq!(*fixture.host.opened.borrow(), ["inherited"]);
        // A replay cannot change the permissions of an existing side.
        let replayed = fixture.sessions.open(&scope(), "tools", capability("read-only")).unwrap();
        assert_eq!((&replayed["view"]["id"], &replayed["view"]["capability"]["tools"]), (&json!(id), &json!("inherited")));
        fixture.ask(&id, "one", "Read this website").unwrap();
        fixture.finished(&id).await;
        let instructions = fixture.host.side.sent.borrow()[0].turn_instructions.clone().unwrap();
        assert!(instructions.contains("Use available search, network, browser, MCP and plugin tools"), "{instructions}");
        assert!(!instructions.contains("Do not modify files"), "{instructions}");
    });
}

#[test]
fn answers_several_questions_and_deduplicates_uncertain_sends() {
    run(async {
        let fixture = Fixture::new();
        let id = fixture.start("open").await;
        fixture.ask(&id, "one", "first").unwrap();
        fixture.ask(&id, "one", "first").unwrap();
        assert_eq!(message(&fixture.ask(&id, "one", "different").unwrap_err()), "failed");
        fixture.finished(&id).await;
        fixture.ask(&id, "two", "follow up").unwrap();
        let view = fixture.finished(&id).await;
        let answers: Vec<&Value> = view["exchanges"].as_array().unwrap().iter().map(|row| &row["answer"]).collect();
        assert_eq!(answers, ["answer:first", "answer:follow up"]);
        assert_eq!((fixture.host.opened.borrow().len(), fixture.host.side.sent.borrow().len()), (1, 2));
        assert_eq!(*fixture.host.records.borrow(), [(Some(usage()), "success"), (Some(usage()), "success")]);
        let revision = view["revision"].as_u64();
        assert!(!fixture.sessions.read(&scope(), &id, revision).unwrap().contains_key("view"));
        fixture.sessions.close(&scope(), &id).await.unwrap();
        assert_eq!(fixture.host.side.disposed.get(), 1);
        assert_eq!(fixture.code(&id), "expired");
        assert_eq!(message(&fixture.sessions.open(&scope(), "open", capability("read-only")).unwrap_err()), "expired");
        let id = fixture.start("new").await;
        assert_eq!(fixture.view(&id)["exchanges"], json!([]));
    });
}

#[test]
fn keeps_ownership_apart_even_for_the_same_user() {
    run(async {
        let fixture = Fixture::new();
        let id = fixture.start("open").await;
        let others = [
            SideScope { device_id: "phone".into(), ..scope() },
            SideScope { user_id: "guest".into(), ..scope() },
            SideScope { conversation_id: "other".into(), ..scope() },
        ];
        for other in others {
            assert_eq!(message(&fixture.sessions.read(&other, &id, None).unwrap_err()), "expired");
            assert_eq!(message(&fixture.sessions.ask(&other, &id, "bad", "secret?", AskAttachments::default()).unwrap_err()), "expired");
            assert_eq!(message(&fixture.sessions.close(&other, &id).await.unwrap_err()), "expired");
        }
        assert_eq!(fixture.host.side.disposed.get(), 0);
    });
}

#[test]
fn stops_only_the_active_turn_and_allows_another_question() {
    run(async {
        let send = |input: SideMessage| -> LocalFuture<'static, Res<AdapterResponse>> {
            Box::pin(async move {
                if input.text == "slow" {
                    let partial = EngineStreamEvent::AssistantText(TextEvent { text: "partial".into(), delta: true, session_id: None });
                    (input.on_engine_event)(partial).await?;
                    input.abort_signal.cancelled().await;
                    input.abort_signal.throw_if_aborted()?;
                }
                Ok(answer("next answer"))
            })
        };
        let fixture = Fixture::with(send, false);
        let id = fixture.start("open").await;
        fixture.ask(&id, "one", "slow").unwrap();
        until("partial", || fixture.view(&id)["exchanges"][0]["answer"] == "partial").await;
        fixture.sessions.stop(&scope(), &id).unwrap();
        let first = fixture.finished(&id).await["exchanges"][0].clone();
        assert_eq!((&first["status"], &first["answer"]), (&json!("stopped"), &json!("partial")));
        assert_eq!(fixture.host.side.disposed.get(), 0);
        assert_eq!(*fixture.host.records.borrow(), [(None, "cancelled")]);
        fixture.ask(&id, "two", "next").unwrap();
        assert_eq!(fixture.finished(&id).await["exchanges"][1]["answer"], "next answer");
    });
}

#[test]
fn disposes_late_opens_after_closing() {
    run(async {
        let fixture = Fixture::new();
        let gate = late_open(&fixture);
        let id = fixture.open("open");
        until("open", || !fixture.host.opened.borrow().is_empty()).await;
        let closing = fixture.sessions.close(&scope(), &id);
        gate.resolve(());
        closing.await.unwrap();
        until("disposal", || fixture.host.side.disposed.get() == 1).await;
        assert_eq!(fixture.code(&id), "expired");
    });
}

#[test]
fn drains_pending_native_opens_before_shutdown_finishes() {
    run(async {
        let fixture = Fixture::new();
        let gate = late_open(&fixture);
        fixture.open("open");
        until("open", || !fixture.host.opened.borrow().is_empty()).await;
        let sessions = fixture.sessions.clone();
        let shutdown = Promise::start(async move {
            sessions.close_all().await;
            Ok(())
        });
        settle().await;
        assert!(!shutdown.is_settled());
        gate.resolve(());
        shutdown.await.unwrap();
        assert_eq!(fixture.host.side.disposed.get(), 1);
    });
}

/// A `dispose` that waits for the test.
fn late_dispose(fixture: &Fixture) -> Deferred<()> {
    let gate = Deferred::new();
    let waiting = gate.clone();
    fixture.host.side.on_dispose(move || {
        let waiting = waiting.promise();
        Box::pin(waiting)
    });
    gate
}

#[test]
fn waits_for_the_cleanup_of_a_closed_handle_during_shutdown() {
    run(async {
        let fixture = Fixture::new();
        let id = fixture.start("open").await;
        let gate = late_dispose(&fixture);
        let closing = fixture.sessions.close(&scope(), &id);
        let sessions = fixture.sessions.clone();
        let shutdown = Promise::start(async move {
            sessions.close_all().await;
            Ok(())
        });
        settle().await;
        assert!(!shutdown.is_settled());
        gate.resolve(());
        closing.await.unwrap();
        shutdown.await.unwrap();
        assert_eq!(fixture.host.side.disposed.get(), 1);
    });
}

#[test]
fn does_not_confirm_native_cleanup_when_disposal_fails() {
    run(async {
        let fixture = Fixture::new();
        let id = fixture.start("open").await;
        fixture.host.side.on_dispose(|| Box::pin(async { Err(JsError::new("private native path")) }));
        let failed = json!({ "ok": false, "error": "failed" });
        assert_eq!(fixture.sessions.close(&scope(), &id).await.unwrap(), failed);
        assert_eq!(fixture.code(&id), "expired");
        // The receipt is replayed, only for its owner.
        assert_eq!(fixture.sessions.close(&scope(), &id).await.unwrap(), failed);
        let other = SideScope { device_id: "another_device".into(), ..scope() };
        assert_eq!(message(&fixture.sessions.close(&other, &id).await.unwrap_err()), "expired");
        assert_eq!(fixture.host.side.disposed.get(), 1);
    });
}

#[test]
fn replaces_an_abandoned_handle_and_waits_for_its_cleanup() {
    run(async {
        let fixture = Fixture::new();
        let old = fixture.start("open").await;
        let gate = late_dispose(&fixture);
        let reopened = fixture.open("reopen");
        until("disposal", || fixture.host.side.disposed.get() == 1).await;
        assert_eq!(fixture.code(&old), "expired");
        assert_eq!(fixture.host.opened.borrow().len(), 1);
        assert_eq!(fixture.view(&reopened)["phase"], "preparing");
        gate.resolve(());
        fixture.finished(&reopened).await;
        assert_eq!(fixture.host.opened.borrow().len(), 2);
    });
}

#[test]
fn serializes_an_open_behind_a_closed_open_that_finishes_late() {
    run(async {
        let fixture = Fixture::new();
        let gate = late_open(&fixture);
        let first = fixture.open("first");
        until("open", || !fixture.host.opened.borrow().is_empty()).await;
        let closed = fixture.sessions.close(&scope(), &first);
        let next = fixture.open("next");
        settle().await;
        assert_eq!(fixture.host.opened.borrow().len(), 1);
        fixture.host.open.replace(None);
        gate.resolve(());
        closed.await.unwrap();
        fixture.finished(&next).await;
        assert_eq!((fixture.host.opened.borrow().len(), fixture.host.side.disposed.get()), (2, 1));
    });
}

#[test]
fn evicts_closed_receipts_instead_of_refusing_new_owners() {
    run(async {
        let fixture = Fixture::new();
        for index in 0..1100 {
            let owner = SideScope { device_id: format!("cli-{}", index % 3), ..scope() };
            let opened = fixture.sessions.open(&owner, &format!("cycle-{index}"), capability("read-only")).unwrap();
            fixture.sessions.close(&owner, opened["view"]["id"].as_str().unwrap()).await.unwrap();
        }
        assert_eq!(fixture.sessions.active_count(None), 0);
        let guest = SideScope { user_id: "guest".into(), ..scope() };
        assert_eq!(fixture.sessions.open(&guest, "fresh", capability("read-only")).unwrap()["ok"], true);
        // Recent receipts still refuse to reopen their closed handle.
        let owner = SideScope { device_id: "cli-1".into(), ..scope() };
        assert_eq!(message(&fixture.sessions.open(&owner, "cycle-1099", capability("read-only")).unwrap_err()), "expired");
    });
}

#[test]
fn records_a_failed_side_answers_measured_usage_once() {
    run(async {
        let billed = || AdapterUsage { estimated_cost_usd: Some(0.001), ..usage() };
        let fixture = Fixture::with(
            move |_| Box::pin(async move { Err(tb_engine_api::errors::with_failed_turn_usage(JsError::new("provider failed"), Some(&billed()))) }),
            false,
        );
        let id = fixture.start("open").await;
        fixture.ask(&id, "one", "question").unwrap();
        fixture.ask(&id, "one", "question").unwrap();
        assert_eq!(fixture.finished(&id).await["exchanges"][0]["status"], "error");
        assert_eq!(*fixture.host.records.borrow(), [(Some(billed()), "error")]);
    });
}

#[test]
fn checks_the_budget_first_and_hides_private_failures() {
    run(async {
        let fixture = Fixture::new();
        fixture.host.before_ask.replace(Some(side_session_error("budget_exhausted")));
        let id = fixture.start("open").await;
        fixture.ask(&id, "one", "question").unwrap();
        let row = fixture.finished(&id).await["exchanges"][0].clone();
        assert_eq!((&row["status"], &row["error"]), (&json!("error"), &json!("budget_exhausted")));
        assert!(fixture.host.side.sent.borrow().is_empty() && fixture.host.records.borrow().is_empty());
        let broken = Fixture::with(|_| Box::pin(async { Err(JsError::new("secret /private/file token=123")) }), false);
        let id = broken.start("open").await;
        broken.ask(&id, "one", "q").unwrap();
        assert!(!json::stringify(&broken.finished(&id).await).contains("/private"));
        assert_eq!(*broken.host.records.borrow(), [(None, "error")]);
    });
}

#[test]
fn expires_abandoned_handles_and_bounds_answers() {
    run(async {
        let fixture = Fixture::with(|_| Box::pin(async { Ok(answer("x".repeat(SIDE_ANSWER_LIMIT + 1))) }), false);
        let id = fixture.start("open").await;
        for index in 0..3 {
            fixture.ask(&id, &format!("q{index}"), "question").unwrap();
            fixture.finished(&id).await;
        }
        let view = fixture.view(&id);
        assert_eq!((view["exchanges"].as_array().unwrap().len(), &view["omitted"], &view["exchanges"][0]["truncated"]), (2, &json!(1), &json!(true)));
        fixture.now.set(fixture.now.get() + SIDE_LEASE_MS as i64 + 1);
        fixture.sessions.sweep();
        assert_eq!(fixture.code(&id), "expired");
        until("disposal", || fixture.host.side.disposed.get() == 1).await;
    });
}

fn reference(id: &str, data: impl AsRef<[u8]>, name: &str, mime: &str) -> SideAttachmentRef {
    let data = data.as_ref();
    SideAttachmentRef { id: id.into(), name: name.into(), mime: mime.into(), size: data.len() as u64, sha256: hash::sha256_hex(data), recording: None }
}

fn plain(id: &str, data: &str) -> SideAttachmentRef {
    reference(id, data, &format!("{id}.txt"), "text/plain")
}

/// The copy an engine gets of a file.
fn copied(reference: &SideAttachmentRef) -> SideAttachment {
    let SideAttachmentRef { id, name, mime, size, .. } = reference.clone();
    SideAttachment { path: format!("/copy/{id}"), attachment_id: id, name, mime, size, kind: "text", text: Some("content".into()), partial: false }
}

fn copying(refs: Vec<SideAttachmentRef>, _: AbortSignal) -> LocalFuture<'static, Res<Vec<SideAttachment>>> {
    Box::pin(async move { Ok(refs.iter().map(copied).collect()) })
}

#[test]
fn passes_verified_copies_and_deduplicates_by_content() {
    run(async {
        let fixture = Fixture::attaching(copying);
        let id = fixture.start("open").await;
        let refs = [reference("att_a", "alpha", "a.md", "text/markdown"), reference("att_b", "png", "b.png", "image/png")];
        let accepted = fixture.attach(&id, "q1", "", &refs, Some(ANY)).unwrap();
        assert_eq!(accepted["view"]["exchanges"][0]["question"], "");
        assert_eq!(
            accepted["view"]["exchanges"][0]["attachments"],
            json!([{ "type": "file", "attachmentId": "att_a", "name": "a.md", "size": 5, "mime": "text/markdown" }, { "type": "image", "attachmentId": "att_b", "title": "b.png" }])
        );
        assert_eq!(fixture.attach(&id, "q1", "", &refs, Some(ANY)).unwrap()["ok"], true);
        let swapped = [refs[1].clone(), refs[0].clone()];
        let changed = [refs[0].clone(), SideAttachmentRef { sha256: hash::sha256_hex("other"), ..refs[1].clone() }];
        for (text, refs) in [("", &swapped), ("", &changed), ("text", &refs)] {
            assert_eq!(message(&fixture.attach(&id, "q1", text, refs, Some(ANY)).unwrap_err()), "failed");
        }
        assert_eq!(fixture.finished(&id).await["exchanges"][0]["status"], "complete");
        assert_eq!(*fixture.host.prepared.borrow(), [(id.clone(), "q1".to_owned(), refs.to_vec())]);
        let paths: Vec<String> = fixture.host.side.sent.borrow()[0].attachments.iter().map(|file| file.path.clone()).collect();
        assert_eq!(paths, ["/copy/att_a", "/copy/att_b"]);
        fixture.sessions.close(&scope(), &id).await.unwrap();
        assert_eq!(*fixture.host.released.borrow(), [(id, None)]);
        assert_eq!(*fixture.host.order.borrow(), ["dispose", "release"]);
    });
}

#[test]
fn refuses_unsupported_or_oversized_files_without_using_the_request_id() {
    run(async {
        let fixture = Fixture::attaching(copying);
        let id = fixture.start("open").await;
        let refused = |refs: &[SideAttachmentRef], support| message(&fixture.attach(&id, "q", "look", refs, support).unwrap_err()).to_owned();
        let image = reference("att_img", "x", "x.png", "image/png");
        assert_eq!(refused(std::slice::from_ref(&image), None), "attachment_unsupported");
        assert_eq!(refused(std::slice::from_ref(&image), Some(TEXT_ONLY)), "attachment_unsupported");
        assert_eq!(refused(&[SideAttachmentRef { size: SIDE_ATTACHMENT_IMAGE_BYTES as u64 + 1, ..image }], Some(ANY)), "attachment_too_large");
        let big = |id: String| SideAttachmentRef { size: 60 * MB, ..plain(&id, "x") };
        assert_eq!(refused(&[big("att_0".into()), big("att_1".into()), big("att_2".into())], Some(ANY)), "attachment_too_large");
        assert_eq!(fixture.view(&id)["exchanges"], json!([]));
        // An SVG is not a native image: content decides, so a text engine may read it.
        let svg = reference("att_svg", "<svg/>", "x.svg", "image/svg+xml");
        assert_eq!(fixture.attach(&id, "q", "look", &[svg], Some(TEXT_ONLY)).unwrap()["ok"], true);
        fixture.finished(&id).await;
        for index in 0..SIDE_HANDLE_ATTACHMENT_BYTES / (60 * MB) {
            fixture.attach(&id, &format!("fill{index}"), "q", &[big(format!("att_f{index}"))], Some(ANY)).unwrap();
            fixture.finished(&id).await;
        }
        assert_eq!(message(&fixture.attach(&id, "over", "q", &[big("att_big".into())], Some(ANY)).unwrap_err()), "attachment_too_large");
    });
}

#[test]
fn rejects_what_a_text_engine_cannot_read_and_marks_prefixes() {
    run(async {
        let fixture = Fixture::attaching(|refs, _| {
            let kind = |id: &str| if id == "att_bin" { "binary" } else { "text" };
            let files =
                refs.iter().map(|file| SideAttachment { kind: kind(&file.id), text: Some("head".into()), partial: file.id == "att_log", ..copied(file) });
            let files = files.collect();
            Box::pin(async move { Ok(files) })
        });
        let id = fixture.start("open").await;
        let (binary, log) = ([plain("att_bin", "%PDF")], [plain("att_log", "long")]);
        fixture.attach(&id, "bin", "read", &binary, Some(TEXT_ONLY)).unwrap();
        let row = fixture.finished(&id).await["exchanges"][0].clone();
        assert_eq!((&row["status"], &row["error"]), (&json!("error"), &json!("attachment_unsupported")));
        assert!(fixture.host.side.sent.borrow().is_empty());
        assert_eq!(*fixture.host.released.borrow(), [(id.clone(), Some("bin".to_owned()))]);
        fixture.attach(&id, "log", "read", &log, Some(TEXT_ONLY)).unwrap();
        let row = fixture.finished(&id).await["exchanges"][1].clone();
        assert_eq!((&row["status"], &row["partialAttachments"]), (&json!("complete"), &json!(["att_log"])));
        // With read-only tools the whole copy remains readable, so nothing is partial.
        fixture.attach(&id, "log2", "read", &log, Some(ANY)).unwrap();
        assert!(fixture.finished(&id).await["exchanges"][2].prop("partialAttachments").is_none());
        // Kimi-like: text and images with path access, but binary documents are refused.
        let kimi = Some(SideAttachments { images: true, any_file: false, paths: true });
        fixture.attach(&id, "log3", "read", &log, kimi).unwrap();
        assert!(fixture.finished(&id).await["exchanges"][3].prop("partialAttachments").is_none());
        fixture.attach(&id, "bin2", "read", &binary, kimi).unwrap();
        assert_eq!(fixture.finished(&id).await["exchanges"][4]["error"], "attachment_unsupported");
        assert_eq!(fixture.host.side.sent.borrow().len(), 3);
    });
}

#[test]
fn returns_the_budget_of_questions_that_never_reached_the_engine() {
    run(async {
        let fixture = Fixture::attaching(|_, _| Box::pin(async { Err(side_session_error("attachment_unavailable")) }));
        let id = fixture.start("open").await;
        // Three failed questions exceed the handle's budget only if failures were kept.
        for question in 0..3 {
            let pair = [0, 1].map(|index| SideAttachmentRef { size: 64 * MB, ..plain(&format!("att_{question}_{index}"), "x") });
            let request = format!("q{question}");
            assert_eq!(fixture.attach(&id, &request, "read", &pair, Some(ANY)).unwrap()["ok"], true);
            let row = fixture.finished(&id).await["exchanges"].as_array().unwrap().last().unwrap().clone();
            assert_eq!((&row["status"], &row["error"]), (&json!("error"), &json!("attachment_unavailable")));
            assert_eq!(fixture.host.released.borrow().last(), Some(&(id.clone(), Some(request))));
        }
        assert!(fixture.host.side.sent.borrow().is_empty());
    });
}

#[test]
fn aborts_the_preparation_on_close() {
    run(async {
        let (gate, signal): (Deferred<Vec<SideAttachment>>, Rc<RefCell<Option<AbortSignal>>>) = (Deferred::new(), Rc::default());
        let (waiting, seen) = (gate.clone(), signal.clone());
        let fixture = Fixture::attaching(move |_, signal| {
            seen.replace(Some(signal));
            Box::pin(waiting.promise())
        });
        let id = fixture.start("open").await;
        fixture.attach(&id, "q", "read", &[plain("att_a", "x")], Some(ANY)).unwrap();
        until("preparation", || signal.borrow().is_some()).await;
        let closing = fixture.sessions.close(&scope(), &id);
        until("abort", || signal.borrow().as_ref().unwrap().is_aborted()).await;
        gate.resolve(Vec::new());
        closing.await.unwrap();
        assert!(fixture.host.side.sent.borrow().is_empty());
        assert!(fixture.host.released.borrow().contains(&(id, None)));
    });
}

#[test]
fn reports_copies_that_cannot_be_removed() {
    run(async {
        let fixture = Fixture::attaching(copying);
        let id = fixture.start("open").await;
        fixture.attach(&id, "q", "read", &[plain("att_a", "x")], Some(ANY)).unwrap();
        fixture.finished(&id).await;
        fixture.host.release_fails.set(true);
        assert_eq!(fixture.sessions.close(&scope(), &id).await.unwrap(), json!({ "ok": false, "error": "failed" }));
    });
}

fn body(pieces: Vec<Vec<u8>>) -> ByteStream {
    Box::pin(futures_util::stream::iter(pieces.into_iter().map(|piece| Ok(Bytes::from(piece)))))
}

/// A download that gives the bytes of `data` by id, cut after three.
fn serving(data: Vec<(&'static str, Vec<u8>)>) -> SideAttachmentDownload {
    let data = Rc::new(data);
    Rc::new(move |id, _| {
        let data = data.clone();
        Box::pin(async move {
            let bytes = &data.iter().find(|(name, _)| *name == id).ok_or_else(|| JsError::new("404 /private/path"))?.1;
            let (head, tail) = bytes.split_at(bytes.len().min(3));
            Ok(body(vec![head.to_vec(), tail.to_vec()]))
        })
    })
}

fn input(directory: String, refs: Vec<SideAttachmentRef>, download: SideAttachmentDownload) -> MaterializeInput {
    MaterializeInput { directory, refs, download, signal: AbortController::new().signal() }
}

#[test]
fn copies_are_verified_classified_and_bounded() {
    run(async {
        let temp = Temp::new();
        let big = format!("{}tail", "汉".repeat(SIDE_INLINE_TEXT_LIMIT - 10));
        let data: Vec<(&'static str, Vec<u8>)> = vec![
            ("att_png", vec![0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0x0d, 0x49, 0x48, 0x44, 0x52]),
            ("att_txt", "héllo 世界\n".into()),
            ("att_bin", vec![0x25, 0x50, 0x44, 0x46, 0, 1]),
            ("att_big", big.into()),
            ("att_rest", b"rest".to_vec()),
        ];
        let named = [
            ("photo", "application/octet-stream"),
            ("../../notes.md", "text/plain"),
            ("spec.pdf", "application/pdf"),
            ("big.log", "text/plain"),
            ("rest.txt", "text/plain"),
        ];
        let refs = data.iter().zip(named).map(|((id, bytes), (name, mime))| reference(id, bytes, name, mime)).collect();
        let directory = temp.path("side_abc/q1");
        let files = materialize_side_attachments(input(directory.clone(), refs, serving(data.clone()))).await.unwrap();
        let kinds: Vec<_> = files.iter().map(|file| (file.attachment_id.as_str(), file.kind, file.mime.as_str())).collect();
        assert_eq!(
            kinds,
            [
                ("att_png", "image", "image/png"),
                ("att_txt", "text", "text/plain"),
                ("att_bin", "binary", "application/pdf"),
                ("att_big", "text", "text/plain"),
                ("att_rest", "text", "text/plain")
            ]
        );
        let texts: Vec<_> = files.iter().map(|file| file.text.as_deref().map(tb_js::string::len16)).collect();
        assert_eq!((files[1].text.as_deref(), files[1].partial), (Some("héllo 世界\n"), false));
        // One shared inline budget per question; the rest stays readable by path.
        assert_eq!((texts[3], files[3].partial), (Some(SIDE_INLINE_TEXT_LIMIT - texts[1].unwrap()), true));
        assert_eq!((files[4].text.as_deref(), files[4].partial), (Some(""), true));
        for (file, (_, bytes)) in files.iter().zip(&data) {
            assert_eq!(tb_js::path::dirname(&file.path), directory);
            assert_eq!(std::fs::read(&file.path).unwrap(), *bytes);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&files[0].path).unwrap().permissions().mode() & 0o077, 0);
        }
    });
}

#[test]
fn long_names_are_cut_on_whole_characters() {
    run(async {
        let temp = Temp::new();
        let names = [format!("a{}.md", "😀".repeat(70)), format!("{}.pdf", "第".repeat(118)), format!("{}.txt", "n".repeat(300))];
        let refs = names.iter().map(|name| reference("att", "x", name, "text/plain")).collect();
        let files = materialize_side_attachments(input(temp.path("side_n/q1"), refs, serving(vec![("att", b"x".to_vec())]))).await.unwrap();
        let written = temp.names("side_n/q1");
        for (file, name) in files.iter().zip(&names) {
            let leaf = tb_js::path::basename(&file.path);
            assert!(written.contains(&leaf.to_owned()));
            assert!(format!("{leaf}.part").len() <= 255);
            assert!(leaf.ends_with(&name[name.rfind('.').unwrap()..]));
            assert_eq!(file.name, *name);
        }
    });
}

#[test]
fn bad_downloads_leave_nothing_behind() {
    run(async {
        let (temp, good) = (Temp::new(), plain("att_a", "abc"));
        let directory = temp.path("side_x/q");
        for data in [vec![("att_a", b"abd".to_vec())], vec![("att_a", b"abcd".to_vec())], vec![("att_a", b"ab".to_vec())], Vec::new()] {
            let failed = materialize_side_attachments(input(directory.clone(), vec![good.clone()], serving(data))).await.unwrap_err();
            assert_eq!(message(&failed), "attachment_unavailable");
        }
        // The stream itself may break too.
        let broken: SideAttachmentDownload = Rc::new(|_, _| {
            let pieces = [Ok(Bytes::from_static(b"ab")), Err(JsError::new("reset"))];
            Box::pin(async move { Ok(Box::pin(futures_util::stream::iter(pieces)) as ByteStream) })
        });
        let failed = materialize_side_attachments(input(directory.clone(), vec![good.clone()], broken)).await.unwrap_err();
        assert_eq!(message(&failed), "attachment_unavailable");
        assert!(temp.names("side_x/q").is_empty());
        let controller = AbortController::new();
        controller.abort_with(JsError::new("closed"));
        let aborted = MaterializeInput { signal: controller.signal(), ..input(directory, vec![good], serving(vec![("att_a", b"abc".to_vec())])) };
        assert_eq!(message(&materialize_side_attachments(aborted).await.unwrap_err()), "closed");
    });
}

#[test]
fn many_small_pieces_are_written_completely() {
    run(async {
        let temp = Temp::new();
        let payload = "0123456789abcdef".repeat(4096).into_bytes();
        let pieces: Vec<Vec<u8>> = payload.chunks(7).map(<[u8]>::to_vec).collect();
        let download: SideAttachmentDownload = Rc::new(move |_, _| {
            let pieces = pieces.clone();
            Box::pin(async move { Ok(body(pieces)) })
        });
        let refs = vec![reference("att_a", &payload, "a.bin", "application/octet-stream")];
        let files = materialize_side_attachments(input(temp.path("side_w/q1"), refs, download)).await.unwrap();
        assert_eq!(std::fs::read(&files[0].path).unwrap(), payload);
    });
}

#[test]
fn removes_one_handle_and_sweeps_only_stale_directories() {
    run(async {
        let temp = Temp::new();
        for name in ["side_live", "side_stale", "side_other", "msg_main"] {
            temp.write(&format!("{name}/q/f"), "x");
        }
        temp.directory("side_live/q2");
        release_side_attachments(&temp.0, "side_live", Some("q2")).await.unwrap();
        release_side_attachments(&temp.0, "side_live", Some("../side_stale")).await.unwrap();
        assert_eq!(temp.names("side_live"), ["q"]);
        release_side_attachments(&temp.0, "side_other", None).await.unwrap();
        release_side_attachments(&temp.0, "../msg_main", None).await.unwrap();
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3 * 60 * 60);
        for name in ["side_stale", "msg_main"] {
            std::fs::File::open(temp.path(name)).unwrap().set_modified(old).unwrap();
        }
        sweep_side_attachments(&temp.0, 2 * 60 * 60_000, None).await;
        assert_eq!(temp.names(""), ["msg_main", "side_live"]);
        sweep_side_attachments(&temp.0, 2 * 60 * 60_000, Some(time::now_ms() + 3 * 60 * 60_000)).await;
        assert_eq!(temp.names(""), ["msg_main"]);
    });
}

/// The Gateway's part of "reports side_session for preparing, idle, and closing
/// side sessions" in `tests/fork-stale-block.test.ts`.
#[test]
fn a_conversation_is_blocked_until_its_reader_is_released() {
    run(async {
        let fixture = Fixture::new();
        let (open, close) = (Deferred::<()>::new(), Deferred::<()>::new());
        let (opening, side) = (open.clone(), fixture.host.side.clone());
        fixture.host.open.replace(Some(Rc::new(move || {
            let (opening, side) = (opening.promise(), side.clone());
            Box::pin(async move {
                opening.await?;
                Ok(side as Rc<dyn SideSession>)
            })
        })));
        let closing = close.clone();
        fixture.host.side.on_dispose(move || Box::pin(closing.promise()));
        let sessions = &fixture.sessions;
        let id = fixture.open("req1");
        assert_eq!((sessions.active_count(Some("main")), sessions.has_open_session("main"), sessions.has_open_session("other")), (1, true, false));
        open.resolve(());
        fixture.finished(&id).await;
        assert_eq!((sessions.active_count(Some("main")), sessions.has_open_session("main")), (0, true));
        let closed = sessions.close(&scope(), &id);
        until("disposal", || fixture.host.side.disposed.get() == 1).await;
        assert!(sessions.has_open_session("main"));
        close.resolve(());
        closed.await.unwrap();
        assert!(!sessions.has_open_session("main"));
        // A side that never opened holds nothing.
        fixture.host.open.replace(Some(Rc::new(|| Box::pin(async { Err(JsError::new("no reader")) }))));
        let failed = fixture.open("req2");
        until("error", || fixture.view(&failed)["phase"] == "error").await;
        assert!(!sessions.has_open_session("main"));
    });
}
