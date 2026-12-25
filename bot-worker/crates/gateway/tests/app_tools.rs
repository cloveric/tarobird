//! What the recorded calls cannot show: repeated, concurrent, interrupted and
//! late deliveries, files changing meanwhile, and the context of a call.
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, Wake};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use tb_engine_api::{AppPlatformTools, ToolCall, ToolCallResult};
use tb_gateway::agent_instructions::AppInstructionOptions;
use tb_gateway::app_channel::{AppToolChannel, LiveChannel};
use tb_gateway::app_delivery::{AppDeliveryCache, AppDeliveryReceipt, FileContent, read_unchanged, strip_already_delivered_app_artifacts};
use tb_gateway::app_tool_registration::{AppToolRegistration, capture_app_tool_version, inherit_app_tool_version};
use tb_gateway::app_tools::{AppToolsInput, create_app_platform_tools};
use tb_gateway::channel::{ArtifactBatch, WidgetPublication, artifact_upload_error};
use tb_gateway::receipts::Receipts;
use tb_gateway::transport::Json;
use tb_js::hash::{sha256_hex, uuid};
use tb_js::json::{ValueExt, stringify};
use tb_js::{AbortController, AbortSignal, AsyncLocal, Deferred, JsError, Res, Snapshot, Value, json, obj};
use tb_media::workbench_image::WorkbenchImage;

mod support;
use support::{run, until};

struct Directory(PathBuf);

impl Directory {
    fn new() -> Self {
        let root = std::fs::canonicalize(std::env::temp_dir()).unwrap().join(format!("tb-app-tools-{}", uuid()));
        std::fs::create_dir_all(root.join("bot/workspace")).unwrap();
        Self(root)
    }
    fn path(&self, name: &str) -> String {
        self.0.join(name).to_str().unwrap().to_owned()
    }
    fn write(&self, name: &str, content: impl AsRef<[u8]>) -> String {
        std::fs::write(self.0.join(name), content).unwrap();
        self.path(name)
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Records what was published and fails as told.
#[derive(Default)]
struct Channel {
    singles: RefCell<Vec<ArtifactBatch>>,
    batches: RefCell<Vec<ArtifactBatch>>,
    failures: RefCell<VecDeque<JsError>>,
    /// Holds publications back until it is settled.
    gate: RefCell<Option<Deferred<()>>>,
    live: Cell<bool>,
}

impl Channel {
    async fn publish(&self, list: &RefCell<Vec<ArtifactBatch>>, input: ArtifactBatch, prefix: &str) -> Res<String> {
        let id = format!("{prefix}_{}", input.conversation_id);
        list.borrow_mut().push(input);
        let failure = self.failures.borrow_mut().pop_front();
        let gate = self.gate.borrow().as_ref().map(Deferred::promise);
        if let Some(gate) = gate {
            gate.await?;
        }
        failure.map_or(Ok(id), Err)
    }
    fn fail(&self, error: JsError) {
        self.failures.borrow_mut().push_back(error);
    }
}

#[async_trait(?Send)]
impl AppToolChannel for Channel {
    async fn send_artifact(&self, input: ArtifactBatch) -> Res<String> {
        self.publish(&self.singles, input, "msg").await
    }
    async fn send_artifact_batch(&self, input: ArtifactBatch) -> Res<String> {
        self.publish(&self.batches, input, "batch").await
    }
    fn live(&self) -> Option<&dyn LiveChannel> {
        self.live.get().then_some(self as _)
    }
}

static TURN: AsyncLocal<String> = AsyncLocal::new();

/// Only the workbench answers: with the turn it was asked in.
#[async_trait(?Send)]
impl LiveChannel for Channel {
    async fn send_widget(&self, _: WidgetPublication) -> Res<(String, Option<Value>)> {
        unimplemented!()
    }
    fn workbench_context_omitted(&self) -> Option<Value> {
        None
    }
    async fn workbench_context(&self) -> Res<Option<Value>> {
        Ok(None)
    }
    async fn workbench(&self, request: &Value, _: &AbortSignal) -> Res<Value> {
        tokio::task::yield_now().await;
        let source = TURN.get().map(|turn| turn.to_string());
        Ok(obj! { "requestId": request["requestId"], "status": "success", "result": obj! { "source": source } })
    }
    async fn workbench_image(&self, _: WorkbenchImage, _: &AbortSignal) -> Res<String> {
        unimplemented!()
    }
    async fn workbench_screenshot(&self, _: &str, _: &str, _: &AbortSignal) -> Res<Bytes> {
        unimplemented!()
    }
    fn supports_canvas_agent(&self) -> bool {
        false
    }
    async fn canvas_agent_tools(&self, _: &AbortSignal) -> Res<Json> {
        unimplemented!()
    }
    async fn canvas_agent_call(&self, _: &str, _: Value, _: Option<&str>, _: &AbortSignal) -> Res<Json> {
        unimplemented!()
    }
    fn supports_plugin_agent(&self) -> bool {
        false
    }
    async fn plugin_agent_sessions(&self, _: &AbortSignal) -> Res<Json> {
        unimplemented!()
    }
    async fn plugin_agent_tools(&self, _: Option<&str>, _: Option<&str>, _: &AbortSignal) -> Res<Json> {
        unimplemented!()
    }
    async fn plugin_agent_call(&self, _: &str, _: Value, _: Option<&str>, _: Option<&str>, _: &AbortSignal) -> Res<Json> {
        unimplemented!()
    }
}

#[derive(Default)]
struct Woken(AtomicBool);

impl Wake for Woken {
    fn wake(self: Arc<Self>) {
        self.0.store(true, Ordering::SeqCst);
    }
}

struct Fixture {
    tools: AppPlatformTools,
    channel: Rc<Channel>,
    controller: AbortController,
    delivered: Rc<RefCell<Vec<AppDeliveryReceipt>>>,
    file: String,
}

fn no_signal() -> AbortSignal {
    AbortController::new().signal()
}

fn fixture(directory: &Directory, conversation_id: &str) -> Fixture {
    fixture_with(directory, conversation_id, None)
}

fn fixture_with(directory: &Directory, conversation_id: &str, delivery_cache: Option<AppDeliveryCache>) -> Fixture {
    let channel = Rc::new(Channel::default());
    let (controller, delivered) = (AbortController::new(), Rc::<RefCell<Vec<AppDeliveryReceipt>>>::default());
    let (state_dir, seen) = (directory.path("bot"), delivered.clone());
    let tools = create_app_platform_tools(AppToolsInput {
        on_delivered: Some(Rc::new(move |receipt| seen.borrow_mut().push(receipt))),
        turn_text: Some("发送图片和文件".into()),
        delivery_cache,
        ..AppToolsInput::new(channel.clone(), Rc::new(Receipts::new(&state_dir)), state_dir, conversation_id, controller.signal())
    });
    Fixture { tools, channel, controller, delivered, file: directory.path("bot/workspace/report.txt") }
}

impl Fixture {
    fn start(&self, name: &str, arguments: Value, call_id: &str) -> impl Future<Output = Res<ToolCallResult>> + use<> {
        (self.tools.call)(ToolCall {
            name: name.into(),
            arguments,
            call_id: call_id.into(),
            session_id: "native-thread".into(),
            abort_signal: no_signal(),
            on_activity: None,
        })
    }
    fn report(&self) -> Value {
        obj! { "path": self.file.as_str(), "kind": "file", "caption": "报告说明" }
    }
    fn send(&self, arguments: Value, call_id: &str) -> impl Future<Output = Res<ToolCallResult>> + use<> {
        self.start("app_send_file", arguments, call_id)
    }
    fn batch(&self, artifacts: Value, call_id: &str) -> impl Future<Output = Res<ToolCallResult>> + use<> {
        self.start("app_send_batch", obj! { "artifacts": artifacts, "caption": "批次说明" }, call_id)
    }
    fn singles(&self) -> usize {
        self.channel.singles.borrow().len()
    }
    fn batches(&self) -> usize {
        self.channel.batches.borrow().len()
    }
}

fn value(result: &ToolCallResult) -> Value {
    json::parse(&result.text).unwrap()
}

fn error(result: &ToolCallResult) -> String {
    assert!(result.is_error, "{result:?}");
    value(result).str_prop("error").unwrap().to_owned()
}

fn test(body: impl AsyncFnOnce(Directory)) {
    let directory = Directory::new();
    directory.write("bot/workspace/report.txt", "verified artifact");
    run(body(directory));
}

#[test]
fn a_receipt_is_scoped_to_its_recipient_and_survives_replay_and_restart() {
    test(async |directory| {
        let h = fixture(&directory, "gw_a");
        let (first, second) = tokio::join!(h.send(h.report(), "delivery-1"), h.send(h.report(), "delivery-1"));
        let (first, second) = (first.unwrap(), second.unwrap());
        assert_eq!(first, second);
        let receipt = value(&first);
        assert_eq!((&receipt["delivered"], &receipt["messageId"]), (&true.into(), &"msg_gw_a".into()));
        assert_eq!(receipt["sha256"], sha256_hex("verified artifact"));
        assert_eq!(h.singles(), 1);
        {
            let sent = h.channel.singles.borrow();
            assert_eq!((sent[0].conversation_id.as_str(), sent[0].caption.as_deref()), ("gw_a", Some("报告说明")));
            assert_eq!(&sent[0].artifacts[0].bytes[..], b"verified artifact");
        }
        let restarted = fixture(&directory, "gw_a");
        assert_eq!(restarted.send(h.report(), "delivery-1").await.unwrap(), first);
        // The replayed receipt also seeds the content cache of the new turn.
        assert_eq!(restarted.send(h.report(), "replayed-fresh-id").await.unwrap(), first);
        assert_eq!(restarted.singles(), 0);
        assert_eq!(restarted.delivered.borrow().len(), 2);
        let changed = h.send(obj! { "path": h.file.as_str(), "kind": "file", "caption": "different" }, "delivery-1").await.unwrap();
        assert_eq!(error(&changed), "tool_call_id_reused_with_different_arguments");
        let other = fixture(&directory, "gw_b");
        other.send(h.report(), "delivery-1").await.unwrap();
        assert_eq!(other.channel.singles.borrow()[0].conversation_id, "gw_b");
    });
}

#[test]
fn overrides_credentials_links_and_ended_turns_send_nothing() {
    test(async |directory| {
        let h = fixture(&directory, "gw_a");
        directory.write("outside.txt", "private");
        let credential = directory.write("bot/workspace/.env", "TOKEN=fixture");
        let mut refused = vec![
            obj! { "path": h.file.as_str(), "kind": "file", "conversationId": "gw_victim" },
            obj! { "path": credential.as_str(), "kind": "file" },
            obj! { "path": "relative.txt", "kind": "file" },
        ];
        #[cfg(unix)]
        {
            let escape = directory.path("bot/workspace/escape.txt");
            std::os::unix::fs::symlink(directory.path("outside.txt"), &escape).unwrap();
            refused.push(obj! { "path": escape, "kind": "file" });
        }
        for (index, arguments) in refused.into_iter().enumerate() {
            assert!(h.send(arguments, &index.to_string()).await.unwrap().is_error);
        }
        let refused = h.batch(json!([h.report(), { "path": credential, "kind": "file" }]), "batch").await.unwrap();
        assert_eq!(value(&refused)["index"], 1);
        h.controller.abort();
        assert_eq!(error(&h.send(h.report(), "late").await.unwrap()), "turn_ended");
        assert_eq!((h.singles(), h.batches(), h.delivered.borrow().len()), (0, 0, 0));
    });
}

#[test]
fn an_uncertain_delivery_is_never_repeated() {
    test(async |directory| {
        let h = fixture(&directory, "gw_a");
        h.channel.fail(JsError::new("lost publish ACK"));
        let first = h.send(h.report(), "one").await.unwrap();
        assert_eq!(error(&first), "delivery_uncertain");
        assert_eq!(h.send(h.report(), "one").await.unwrap(), first);
        // Neither under a fresh call id, nor as a member of a batch, nor after a restart.
        assert_eq!(error(&h.send(h.report(), "two").await.unwrap()), "delivery_uncertain");
        assert_eq!(error(&h.batch(json!([h.report()]), "batch").await.unwrap()), "batch_overlaps_existing_delivery");
        let restarted = fixture(&directory, "gw_a");
        assert_eq!(restarted.send(h.report(), "one").await.unwrap(), first);
        assert_eq!((h.singles(), restarted.singles(), h.delivered.borrow().len()), (1, 0, 0));
    });
}

#[test]
fn a_failed_upload_is_definite_and_can_be_repaired() {
    for failure in [artifact_upload_error("too-large", Some(413), None), artifact_upload_error("upload_failed", None, None)] {
        test(async move |directory| {
            let h = fixture(&directory, "gw_a");
            h.channel.fail(failure.clone());
            let failed = h.send(h.report(), "one").await.unwrap();
            assert_eq!(error(&failed), failure.message());
            assert_eq!((&value(&failed)["published"], &value(&failed)["retryable"]), (&false.into(), &true.into()));
            assert_eq!(h.send(h.report(), "one").await.unwrap(), failed);
            assert_eq!(h.singles(), 1);
            assert_eq!(value(&h.send(h.report(), "corrected-file").await.unwrap())["delivered"], true);
            assert_eq!(h.singles(), 2);
        });
    }
}

#[test]
fn equal_files_are_sent_once_and_changed_bytes_again() {
    test(async |directory| {
        let h = fixture(&directory, "gw_a");
        let (first, second) = tokio::join!(h.send(h.report(), "first"), h.send(h.report(), "second"));
        assert_eq!(first.unwrap(), second.unwrap());
        assert_eq!(h.singles(), 1);
        let timeline = std::fs::read_to_string(directory.path("bot/timeline.log.jsonl")).unwrap();
        assert_eq!(timeline.matches(r#""type":"file.accepted""#).count(), 1);
        directory.write("bot/workspace/report.txt", "changed bytes");
        h.send(h.report(), "updated").await.unwrap();
        assert_eq!(h.singles(), 2);
    });
}

#[test]
fn a_batch_reserves_its_members_while_it_is_sent() {
    test(async |directory| {
        let h = fixture(&directory, "gw_a");
        let other = directory.write("bot/workspace/other.txt", "other");
        let gate = Deferred::<()>::new();
        *h.channel.gate.borrow_mut() = Some(gate.clone());
        let list = json!([h.report(), { "path": other, "kind": "file" }]);
        let batch = h.batch(list.clone(), "batch");
        until("batch", || h.batches() == 1).await;
        // The single call shares the publication in flight, another batch may not repeat a part of it.
        let single = h.send(h.report(), "single");
        let same = h.batch(list, "same");
        assert_eq!(error(&h.batch(json!([h.report()]), "overlap").await.unwrap()), "batch_overlaps_existing_delivery");
        gate.resolve(());
        let batch = batch.await.unwrap();
        assert_eq!(batch, same.await.unwrap());
        assert_eq!(value(&single.await.unwrap())["messageId"], "batch_gw_a");
        assert_eq!((h.singles(), h.batches()), (0, 1));
        let receipt = value(&batch);
        assert_eq!((&receipt["files"][0]["name"], &receipt["files"][0]["size"]), (&"report.txt".into(), &17.into()));
        assert!(!batch.text.contains(&h.file));

        let restored = fixture(&directory, "gw_a");
        assert_eq!(restored.batch(json!([h.report(), { "path": other, "kind": "file" }]), "batch").await.unwrap(), batch);
        assert_eq!(restored.batch(json!([h.report(), { "path": other, "kind": "file" }]), "fresh").await.unwrap(), batch);
        assert_eq!(value(&restored.send(h.report(), "member").await.unwrap())["messageId"], "batch_gw_a");
        assert_eq!((restored.batches(), restored.singles()), (0, 0));
        // The restored calls name both files each, the shared single call its own.
        assert_eq!(restored.delivered.borrow().len(), 5);
        assert_eq!(error(&restored.batch(json!([h.report()]), "batch").await.unwrap()), "tool_call_id_reused_with_different_arguments");
        directory.write("bot/workspace/report.txt", "new file bytes");
        h.batch(json!([h.report()]), "updated").await.unwrap();
        assert_eq!(h.batches(), 2);
    });
}

#[test]
fn a_batch_fails_as_a_whole() {
    test(async |directory| {
        let h = fixture(&directory, "gw_a");
        let list = json!([h.report()]);
        h.channel.fail(artifact_upload_error("upload_failed", None, None));
        assert_eq!(error(&h.batch(list.clone(), "first").await.unwrap()), "upload_failed");
        h.channel.fail(JsError::new("publish acknowledgment lost"));
        assert_eq!(error(&h.batch(list.clone(), "second").await.unwrap()), "delivery_uncertain");
        assert_eq!(error(&h.batch(list, "third").await.unwrap()), "delivery_uncertain");
        assert_eq!(error(&h.send(h.report(), "single").await.unwrap()), "delivery_uncertain");
        assert_eq!((h.batches(), h.singles(), h.delivered.borrow().len()), (2, 0, 0));
    });
}

#[test]
fn a_batch_never_repeats_a_delivered_file() {
    test(async |directory| {
        let h = fixture(&directory, "gw_a");
        h.send(h.report(), "one").await.unwrap();
        assert_eq!(error(&h.batch(json!([h.report()]), "two").await.unwrap()), "batch_overlaps_existing_delivery");
        h.controller.abort();
        assert_eq!(error(&h.batch(json!([h.report()]), "cancelled").await.unwrap()), "turn_ended");
        assert_eq!(h.batches(), 0);
    });
}

/// The engine asks for the tools of the main turn and of its background work
/// separately; both must see what the other sent.
#[test]
fn tools_with_one_cache_share_their_publications() {
    test(async |directory| {
        let cache = AppDeliveryCache::default();
        let (main, background) = (fixture_with(&directory, "gw_a", Some(cache.clone())), fixture_with(&directory, "gw_a", Some(cache)));
        let first = main.send(main.report(), "main").await.unwrap();
        assert_eq!(background.send(main.report(), "background").await.unwrap(), first);
        assert_eq!((main.singles(), background.singles()), (1, 0));
    });
}

#[test]
fn a_call_goes_on_when_nobody_waits_for_it() {
    test(async |directory| {
        let h = fixture(&directory, "gw_a");
        let gate = Deferred::<()>::new();
        *h.channel.gate.borrow_mut() = Some(gate.clone());
        drop(h.send(h.report(), "one"));
        until("publication", || h.singles() == 1).await;
        gate.resolve(());
        until("receipt", || h.delivered.borrow().len() == 1).await;
        assert_eq!(value(&h.send(h.report(), "one").await.unwrap())["messageId"], "msg_gw_a");
        assert_eq!(h.singles(), 1);
    });
}

#[test]
fn a_turn_that_ends_while_sending_stays_uncertain() {
    test(async |directory| {
        let h = fixture(&directory, "gw_a");
        let gate = Deferred::<()>::new();
        *h.channel.gate.borrow_mut() = Some(gate.clone());
        h.channel.fail(JsError::aborted());
        let call = h.send(h.report(), "one");
        until("publication", || h.singles() == 1).await;
        h.controller.abort();
        gate.resolve(());
        let result = call.await.unwrap();
        assert_eq!(error(&result), "turn_ended");
        assert!(result.text.contains("Check the conversation before retrying"));
        // The receipt keeps no claim that nothing was published.
        let next = fixture(&directory, "gw_a");
        assert_eq!(error(&next.send(h.report(), "one").await.unwrap()), "delivery_uncertain");
        assert_eq!(next.singles(), 0);
    });
}

#[test]
fn a_file_that_changes_meanwhile_is_not_read() {
    test(async |directory| {
        let file = directory.path("bot/workspace/report.txt");
        let identity = |path: &str| {
            let info = tb_js::fs::describe(&std::fs::metadata(path).unwrap());
            (info.size, format!("inode:{}:{}", info.dev, info.ino))
        };
        let (size, same) = identity(&file);
        let expected = FileContent { bytes: Bytes::from_static(b"verified artifact"), sha256: sha256_hex("verified artifact") };
        assert_eq!(read_unchanged(&file, size, &same, None).await.unwrap(), Some(expected));
        // Between the check of the path and the opening: shorter, longer, another file.
        assert_eq!(read_unchanged(&file, size + 1, &same, None).await.unwrap(), None);
        assert_eq!(read_unchanged(&file, size - 1, &same, None).await.unwrap(), None);
        let other = directory.write("bot/workspace/other.txt", "verified artifact");
        if cfg!(unix) {
            assert_eq!(read_unchanged(&other, size, &same, None).await.unwrap(), None);
            #[cfg(unix)]
            {
                let link = directory.path("bot/workspace/link.txt");
                std::os::unix::fs::symlink(&file, &link).unwrap();
                assert!(read_unchanged(&link, size, &same, None).await.is_err());
            }
        }
        // Between the opening and the end of the reading.
        for change in ["", "changed artifact!", "a longer text than before"] {
            let mut tries = 0;
            loop {
                directory.write("bot/workspace/report.txt", "verified artifact");
                let (size, same) = identity(&file);
                let mut reading = Box::pin(read_unchanged(&file, size, &same, None));
                // The opened file waits until the reading is polled again.
                let opened = Arc::new(Woken::default());
                let first = reading.as_mut().poll(&mut Context::from_waker(&opened.clone().into()));
                let read = if let Poll::Ready(read) = first {
                    read.unwrap()
                } else {
                    until("opened", || opened.0.load(Ordering::SeqCst)).await;
                    directory.write("bot/workspace/report.txt", change);
                    reading.await.unwrap()
                };
                tries += 1;
                // A file that was opened at once has been read before it changed.
                if read.is_none() || tries == 100 {
                    assert_eq!(read, None, "{change:?}");
                    break;
                }
            }
        }
        // An ended turn does not read any more.
        directory.write("bot/workspace/report.txt", "verified artifact");
        let (size, same) = identity(&file);
        let controller = AbortController::new();
        controller.abort();
        assert!(read_unchanged(&file, size, &same, Some(&controller.signal())).await.is_err());
    });
}

#[test]
fn a_large_file_does_not_hold_up_other_work() {
    test(async |directory| {
        let h = fixture(&directory, "gw_a");
        let large = directory.write("bot/workspace/large.bin", vec![7; 64 * 1024 * 1024]);
        let (longest, done) = (Rc::new(Cell::new(Duration::ZERO)), Rc::new(Cell::new(false)));
        let (measured, stop) = (longest.clone(), done.clone());
        let ticking = tokio::task::spawn_local(async move {
            while !stop.get() {
                let started = std::time::Instant::now();
                tokio::time::sleep(Duration::from_millis(1)).await;
                measured.set(measured.get().max(started.elapsed()));
            }
        });
        let started = std::time::Instant::now();
        assert!(!h.send(obj! { "path": large, "kind": "file" }, "large").await.unwrap().is_error);
        let took = started.elapsed();
        done.set(true);
        ticking.await.unwrap();
        eprintln!("64 MiB took {took:?}, longest pause {:?}", longest.get());
        assert!(longest.get() < Duration::from_millis(250).max(took / 4), "{:?} of {took:?}", longest.get());
    });
}

#[test]
fn a_late_call_runs_in_the_turn_that_made_the_tools() {
    test(async |directory| {
        let make = || {
            let h = fixture(&directory, "chat");
            h.channel.live.set(true);
            h
        };
        let (first, reader) = TURN.scope("first".to_owned(), async { (make(), Snapshot::current()) }).await;
        let second = TURN.scope("second".to_owned(), async { make() }).await;
        (first.tools.register)("persistent-thread".into()).await.unwrap();
        // A persistent engine still reads its output in the context of the first turn.
        let restored = reader.bind((second.tools.for_session.clone().unwrap())("persistent-thread".into())).await.unwrap().unwrap();
        let call = || ToolCall {
            name: "app_workbench".into(),
            arguments: obj! { "requestId": "read", "operation": "whiteboard.read" },
            call_id: "read".into(),
            session_id: "persistent-thread".into(),
            abort_signal: no_signal(),
            on_activity: None,
        };
        let result = reader.run(|| (restored.call)(call())).await.unwrap();
        assert_eq!(value(&result)["result"]["source"], "second");
        let result = reader.bind((second.tools.call)(call())).await.unwrap();
        assert_eq!(value(&result)["result"]["source"], "second");
        assert_eq!(value(&(first.tools.call)(call()).await.unwrap())["result"]["source"], "first");
    });
}

const V1: &str = "8ef5114a6d1726e315c98b2f864bcd5fda7518204122312ae1454e722942972b";

#[test]
fn a_session_keeps_the_tools_it_was_registered_with() {
    test(async |directory| {
        let h = fixture(&directory, "gw_a");
        let registered = |tools: &AppPlatformTools, id: &str| (tools.is_registered)(id.into());
        let of_session = |tools: &AppPlatformTools, id: &str| (tools.for_session.clone().unwrap())(id.into());
        assert!(!registered(&h.tools, "old-native").await.unwrap());
        assert!(of_session(&h.tools, "old-native").await.unwrap().is_none());
        let state_dir = directory.path("bot");
        let record = PathBuf::from(&state_dir).join("app-tool-threads").join(format!("{}.json", sha256_hex("old-native")));
        let before = stringify(&obj! { "toolVersion": V1 });
        std::fs::create_dir_all(record.parent().unwrap()).unwrap();
        std::fs::write(&record, &before).unwrap();
        let old = of_session(&h.tools, "old-native").await.unwrap().unwrap();
        assert!(registered(&h.tools, "old-native").await.unwrap());
        assert_eq!(sha256_hex(stringify(&*old.definitions)), V1);
        assert!(!format!("{}{}", old.instructions, old.turn_instructions.clone().unwrap()).contains("app_send_batch"));
        (h.tools.register)("new-native".into()).await.unwrap();
        // Another process of the same Bot finds it.
        let next = fixture(&directory, "gw_b");
        let new = of_session(&next.tools, "new-native").await.unwrap().unwrap();
        assert!(new.instructions.contains("app_send_batch"));
        assert_eq!(new.definitions, next.tools.definitions);
        // The old set registers itself again as what it is.
        (old.register)("resumed".into()).await.unwrap();
        assert_eq!(capture_app_tool_version(&state_dir, "resumed").await.unwrap().as_deref(), Some(V1));
        assert_eq!(std::fs::read_to_string(&record).unwrap(), before);
        for damaged in [r#"{"toolVersion":"unknown-version"}"#, "{broken", r#"{"toolVersion":""}"#, "null"] {
            std::fs::write(&record, damaged).unwrap();
            assert!(!registered(&h.tools, "old-native").await.unwrap(), "{damaged}");
            assert!(of_session(&h.tools, "old-native").await.unwrap().is_none(), "{damaged}");
        }
    });
}

#[test]
fn a_fork_inherits_the_tools_of_its_source() {
    test(async |directory| {
        let state_dir = directory.path("bot");
        let source = AppToolRegistration::new(&state_dir, "source");
        // Missing is a session without tools: a fork gets none either.
        assert_eq!(capture_app_tool_version(&state_dir, "source").await.unwrap(), None);
        inherit_app_tool_version(&state_dir, "fork-of-nothing", None).await.unwrap();
        assert_eq!(capture_app_tool_version(&state_dir, "fork-of-nothing").await.unwrap(), None);
        source.write(V1).await.unwrap();
        let version = capture_app_tool_version(&state_dir, "source").await.unwrap();
        assert_eq!(version.as_deref(), Some(V1));
        // Finalizing twice changes nothing; a later registration of the source neither.
        inherit_app_tool_version(&state_dir, "fork", version.as_deref()).await.unwrap();
        source.write("later").await.unwrap();
        inherit_app_tool_version(&state_dir, "fork", version.as_deref()).await.unwrap();
        assert_eq!(capture_app_tool_version(&state_dir, "fork").await.unwrap().as_deref(), Some(V1));
        for other in [Some("other"), None] {
            let error = inherit_app_tool_version(&state_dir, "fork", other).await.unwrap_err();
            assert_eq!(error.message(), "history_app_tools_conflict");
        }
        assert_eq!(capture_app_tool_version(&state_dir, "fork").await.unwrap().as_deref(), Some(V1));
        // Unreadable is not missing.
        let record = Path::new(&state_dir).join("app-tool-threads").join(format!("{}.json", sha256_hex("source")));
        std::fs::write(record, "{broken").unwrap();
        assert!(capture_app_tool_version(&state_dir, "source").await.is_err());
        let h = fixture(&directory, "fork-chat");
        let inherited = (h.tools.for_session.clone().unwrap())("fork".into()).await.unwrap().unwrap();
        assert_eq!(sha256_hex(stringify(&*inherited.definitions)), V1);
    });
}

#[test]
fn delivered_versions_leave_the_reply_and_changed_ones_stay() {
    test(async |directory| {
        let h = fixture(&directory, "gw_a");
        let actual = directory.write("bot/workspace/draft paper.txt", "delivered");
        let encoded = directory.path("bot/workspace/draft%20paper.txt");
        h.send(obj! { "path": actual.as_str(), "kind": "file" }, "draft").await.unwrap();
        let receipts = h.delivered.take();
        let marker = format!("[send-file:{encoded}]");
        let strip = async |receipts: &[AppDeliveryReceipt], queued: &[&String]| {
            let queued: Vec<String> = queued.iter().map(|path| (*path).clone()).collect();
            strip_already_delivered_app_artifacts(&marker, receipts, &queued).await
        };
        assert_eq!(strip(&receipts, &[]).await, "");
        assert_eq!(strip(&[], &[&actual]).await, "");
        assert_eq!(strip(&[], &[&encoded]).await, "");
        directory.write("bot/workspace/draft paper.txt", "new version");
        assert_eq!(strip(&receipts, &[]).await, marker);
        // A file with that very name wins over the decoded one.
        directory.write("bot/workspace/draft%20paper.txt", "literal");
        assert_eq!(strip(&[], &[&actual]).await, marker);

        h.send(h.report(), "report").await.unwrap();
        let receipts = h.delivered.take();
        let file = &h.file;
        let other = directory.path("other.txt");
        let payload = obj! { "name": "send.batch", "payload": obj! { "files": json!([{ "path": file }, { "path": other, "caption": "other caption" }]) } };
        let text = format!("[send-file:{file}]\n`[send-file:{file}]`\n```tool-call\n{}\n```", stringify(&payload));
        let cleaned = strip_already_delivered_app_artifacts(&text, &receipts, &[]).await;
        assert!(cleaned.contains(&format!("`[send-file:{file}]`")), "{cleaned}");
        assert_eq!(cleaned.matches("report.txt").count(), 1, "{cleaned}");
        assert!(cleaned.contains("other caption") && cleaned.contains("other.txt"), "{cleaned}");
        directory.write("bot/workspace/report.txt", "updated final artifact");
        let directive = format!("[send-file:{file}]");
        assert_eq!(strip_already_delivered_app_artifacts(&directive, &receipts, &[]).await, directive);
    });
}

/// Without widgets the tools are smaller; the setting of the call decides, not
/// the one of the Host.
#[test]
fn options_reach_every_set_of_tools() {
    test(async |directory| {
        let state_dir = directory.path("bot");
        let tools = create_app_platform_tools(AppToolsInput {
            options: AppInstructionOptions { widgets_enabled: Some(false), ..Default::default() },
            suppress_delivery: true,
            ..AppToolsInput::new(Rc::new(Channel::default()), Rc::new(Receipts::new(&state_dir)), state_dir, "conv", AbortController::new().signal())
        });
        assert!(!stringify(&*tools.definitions).contains(r#""widgets""#));
        assert!(tools.instructions.ends_with("do not publish attachments or emit delivery directives."));
        (tools.register)("one".into()).await.unwrap();
        let own = (tools.for_session.clone().unwrap())("one".into()).await.unwrap().unwrap();
        assert_eq!((own.definitions, own.instructions), (tools.definitions, tools.instructions));
    });
}
