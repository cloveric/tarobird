//! `tests/gateway-side-audio.test.ts`, `tests/gateway-side-delivery.test.ts`
//! and the side conversations of `tests/saved-workspaces.test.ts`.
mod calls_support;
mod support;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use async_trait::async_trait;
use bytes::Bytes;
use calls_support::{Connected, FakeSide, Temp, answer};
use support::{message, run, until};
use tb_core_api::{BridgeOpenSide, CoreBridge, MediaKind, TranscribeMedia, TranscribeOptions, TurnInput, TurnResponse};
use tb_engine_api::{AppPlatformTools, SideAttachments, SideCapability, SideReadOnly, SideResidue, SideSession, ToolCall, ToolCallResult, ToolDefinition};
use tb_gateway::channel::{ArtifactBatch, GatewayArtifact, artifact_upload_error};
use tb_gateway::receipts::ReceiptResult;
use tb_gateway::side::{GatewaySideSessions, SideServices, instance_attachment_download};
use tb_gateway::side_attachments::{ByteStream, SIDE_INLINE_TEXT_LIMIT, SideAttachmentDownload};
use tb_gateway::side_delivery::{CreateSideTools, SideToolsInput};
use tb_gateway::side_delivery::{SIDE_DELIVERY_FILES, SideChannel, SideDeliveryBudget, SideDeliveryInput, create_side_delivery_tools};
use tb_js::json::ValueExt;
use tb_js::promise::{LocalFuture, spawn};
use tb_js::{AbortController, AbortSignal, Deferred, JsError, Promise, Res, Value, hash, json, obj};
use tb_media::artifact_paths::{ArtifactKind, workspace_artifact_root_for};
use tb_media::channel_profile::ChannelProfile;
use tb_media::media_transcript::partial_media_transcription_error;
use tb_protocol::side::side_reply_schema;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// NUL bytes keep the recording out of the text and image paths, as real audio
/// does.
const VOICE: [u8; 16] = [0, 0, 0, 0x18, 0x66, 0x74, 0x79, 0x70, 0x4d, 0x34, 0x41, 0x20, 0, 0, 0, 0];

struct SideBridge {
    side: Rc<FakeSide>,
    capability: SideCapability,
    opened: RefCell<Vec<BridgeOpenSide>>,
    asked: RefCell<Vec<Option<String>>>,
}

impl SideBridge {
    fn new(side: Rc<FakeSide>, capability: SideCapability) -> Rc<Self> {
        Rc::new(Self { side, capability, opened: RefCell::default(), asked: RefCell::default() })
    }
}

#[async_trait(?Send)]
impl CoreBridge for SideBridge {
    async fn handle_authorized_message(&self, _: TurnInput) -> Res<TurnResponse> {
        unreachable!()
    }
    fn side_capability(&self, workspace_override: Option<&str>, _: bool) -> SideCapability {
        self.asked.borrow_mut().push(workspace_override.map(str::to_owned));
        self.capability
    }
    async fn open_side_session(&self, input: BridgeOpenSide) -> Res<Rc<dyn SideSession>> {
        self.opened.borrow_mut().push(input);
        Ok(self.side.clone())
    }
}

fn native() -> SideCapability {
    SideCapability {
        native_context: true,
        concurrent: true,
        read_only: SideReadOnly::Enforced,
        inherits_tools: false,
        delivery: false,
        residue: SideResidue::None,
        sees_in_progress_turn: true,
        attachments: None,
    }
}

type Bodies = Rc<RefCell<HashMap<String, Vec<u8>>>>;

/// Side conversations of one Bot in a temporary state directory.
struct Fixture {
    temp: Temp,
    side: GatewaySideSessions,
    bridge: Rc<SideBridge>,
    bodies: Bodies,
}

fn scoped(conversation_id: &str, more: Value) -> Value {
    let mut request = json!({ "conversationId": conversation_id, "userId": "owner", "deviceId": "desktop" });
    request.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    request
}

impl Fixture {
    fn new(any_file: bool, transcribe: Option<TranscribeMedia>) -> Self {
        let bodies = Bodies::default();
        let served = bodies.clone();
        let download: SideAttachmentDownload = Rc::new(move |id, _| {
            let bytes = Bytes::from(served.borrow()[&id].clone());
            Box::pin(async move { Ok(Box::pin(futures_util::stream::iter([Ok(bytes)])) as ByteStream) })
        });
        let capability = SideCapability { attachments: Some(SideAttachments { images: true, any_file, paths: false }), ..native() };
        let services = SideServices { download: Some(download), transcribe, ..SideServices::default() };
        let temp = Temp::new();
        temp.write("config.json", r#"{"engine":"claude","locale":"zh"}"#);
        Self::with(temp, capability, services, FakeSide::answering("answer"), bodies)
    }

    fn with(temp: Temp, capability: SideCapability, services: SideServices, side: Rc<FakeSide>, bodies: Bodies) -> Self {
        let bridge = SideBridge::new(side, capability);
        let side = GatewaySideSessions::new(bridge.clone(), &temp.0, "bot", Rc::new(|_| Box::pin(async { Ok(true) })), services);
        Self { temp, side, bridge, bodies }
    }

    fn file(&self, id: &str, name: &str, mime: &str, bytes: &[u8], recording: Option<bool>) -> Value {
        self.bodies.borrow_mut().insert(id.to_owned(), bytes.to_vec());
        obj! { "id": id, "name": name, "mime": mime, "size": bytes.len(), "sha256": hash::sha256_hex(bytes), "recording" ?: recording }
    }

    fn voice(&self, id: &str, name: &str, mime: &str, recording: Option<bool>) -> Value {
        self.file(id, name, mime, &VOICE, recording)
    }

    /// A reply that a client accepts.
    async fn call_in(&self, conversation_id: &str, method: &str, more: Value) -> Value {
        let reply = self.side.call(method, scoped(conversation_id, more)).await.unwrap();
        assert_eq!(side_reply_schema().parse(&reply).unwrap(), reply);
        reply
    }

    async fn call(&self, method: &str, more: Value) -> Value {
        self.call_in("gw_chat", method, more).await
    }

    async fn idle(&self, conversation_id: &str, side_id: &str) -> Value {
        loop {
            let view = self.call_in(conversation_id, "side.read", json!({ "sideId": side_id })).await["view"].clone();
            if view["phase"] == "idle" {
                return view;
            }
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
    }

    async fn open_in(&self, conversation_id: &str, more: Value) -> String {
        let opened = self.call_in(conversation_id, "side.open", more).await;
        let id = opened["view"]["id"].as_str().unwrap_or_else(|| panic!("{opened}")).to_owned();
        self.idle(conversation_id, &id).await;
        id
    }

    async fn open(&self) -> String {
        self.open_in("gw_chat", json!({ "requestId": "open" })).await
    }

    /// The finished exchange of one question.
    async fn ask(&self, side_id: &str, request_id: &str, text: &str, files: &[Value]) -> Value {
        let files = (!files.is_empty()).then_some(files);
        self.call("side.ask", obj! { "sideId": side_id, "requestId": request_id, "text": text, "attachments" ?: files }).await;
        let view = self.idle("gw_chat", side_id).await;
        view["exchanges"].as_array().unwrap().iter().find(|row| row["id"] == request_id).unwrap().clone()
    }

    fn copies(&self) -> String {
        workspace_artifact_root_for(&self.temp.0, ArtifactKind::Input, ChannelProfile::Gateway)
    }

    fn sent(&self) -> usize {
        self.bridge.side.sent.borrow().len()
    }
}

type Calls = Rc<RefCell<Vec<(String, TranscribeOptions)>>>;

/// A transcriber that gives these results in turn.
fn transcriber(results: Vec<Res<String>>) -> (Option<TranscribeMedia>, Calls) {
    let calls = Calls::default();
    let (seen, results) = (calls.clone(), RefCell::new(results.into_iter()));
    let transcribe: TranscribeMedia = Rc::new(move |file, options| {
        assert_eq!(std::fs::read(&file).unwrap(), VOICE);
        seen.borrow_mut().push((file, options));
        let result = results.borrow_mut().next().unwrap_or_else(|| Err(JsError::new("must not be called")));
        Box::pin(async move { result })
    });
    (Some(transcribe), calls)
}

#[test]
fn reports_audio_only_to_callers_that_opt_in() {
    run(async {
        let fixture = Fixture::new(false, transcriber(Vec::new()).0);
        let opted = fixture.call("side.status", json!({ "attachments": true, "audio": true })).await;
        assert_eq!((&opted["capability"]["attachments"]["files"], &opted["capability"]["attachments"]["audio"]), (&json!("text"), &json!(true)));
        let plain = fixture.call("side.status", json!({ "attachments": true })).await;
        assert!(plain["capability"]["attachments"].is_object() && plain["capability"]["attachments"].prop("audio").is_none());
        let audio_only = fixture.call("side.status", json!({ "audio": true })).await;
        assert!(audio_only["capability"].prop("attachments").is_none());
        let without = Fixture::new(false, None).call("side.status", json!({ "attachments": true, "audio": true })).await;
        assert!(without["capability"]["attachments"].is_object() && without["capability"]["attachments"].prop("audio").is_none());
        fixture.side.close().await;
    });
}

#[test]
fn gives_a_text_engine_the_transcript_never_the_recording() {
    run(async {
        let (transcribe, calls) = transcriber(vec![Ok("明天下午三点开会".into())]);
        let fixture = Fixture::new(false, transcribe);
        let (audio, side) = (fixture.voice("att_voice", "voice-1.m4a", "audio/mp4", Some(true)), fixture.open().await);
        let row = fixture.ask(&side, "ask", "强制本地转写 这段说了什么", &[audio]).await;
        assert_eq!((&row["status"], &row["answer"]), (&json!("complete"), &json!("answer")));
        assert_eq!((&row["attachments"][0]["type"], &row["attachments"][0]["mime"]), (&json!("file"), &json!("audio/mp4")));
        let (file, options) = calls.borrow()[0].clone();
        assert!(file.starts_with(&tb_js::path::join(&[&fixture.copies(), &side, "ask"])), "{file}");
        assert_eq!(
            (options.message_text.as_deref(), options.media_kind, options.state_dir.as_ref()),
            (Some("强制本地转写 这段说了什么"), Some("audio"), Some(&fixture.temp.0))
        );
        // Temporary by design: no host transcript cache entry outlives the side handle.
        assert!(options.reuse.is_none() && options.abort_signal.is_some());
        let delivered = fixture.bridge.side.sent.borrow()[0].attachments[0].clone();
        assert_eq!(
            (delivered.attachment_id.as_str(), delivered.name.as_str(), delivered.mime.as_str(), delivered.kind),
            ("att_voice", "voice-1.m4a", "text/plain", "text")
        );
        let text = delivered.text.unwrap();
        assert!(text.contains("[Bridge media transcription completed]") && text.contains("明天下午三点开会"), "{text}");
        assert!(!delivered.partial);
        assert_eq!(delivered.path, format!("{file}.transcript.txt"));
        assert_eq!(std::fs::read_to_string(&delivered.path).unwrap(), text);
        fixture.side.close().await;
        assert!(!std::fs::exists(tb_js::path::join(&[&fixture.copies(), &side])).unwrap());
    });
}

#[test]
fn a_failed_or_empty_transcription_can_be_retried() {
    run(async {
        let (transcribe, calls) = transcriber(vec![Err(JsError::new("ASR not configured")), Ok("   ".into()), Ok("可以重试".into())]);
        let fixture = Fixture::new(false, transcribe);
        let (audio, side) = (fixture.voice("att_voice", "voice-2.webm", "audio/webm", Some(true)), fixture.open().await);
        for request in ["broken", "silent"] {
            let row = fixture.ask(&side, request, "", std::slice::from_ref(&audio)).await;
            assert_eq!((&row["status"], &row["error"]), (&json!("error"), &json!("failed")));
            assert!(!std::fs::exists(tb_js::path::join(&[&fixture.copies(), &side, request])).unwrap());
        }
        assert_eq!(fixture.sent(), 0);
        assert_eq!(fixture.ask(&side, "retry", "", &[audio]).await["status"], "complete");
        // webm is also a video container: the transcriber still checks its streams.
        assert_eq!(calls.borrow()[2].1.media_kind, Some("unknown"));
        assert!(fixture.bridge.side.sent.borrow()[0].attachments[0].text.as_ref().unwrap().contains("可以重试"));
        fixture.side.close().await;
    });
}

#[test]
fn stops_the_transcription_itself() {
    run(async {
        let signal: Rc<RefCell<Option<AbortSignal>>> = Rc::default();
        let seen = signal.clone();
        let transcribe: TranscribeMedia = Rc::new(move |_, options| {
            let signal = options.abort_signal.unwrap();
            seen.replace(Some(signal.clone()));
            Box::pin(async move { signal.race(std::future::pending()).await })
        });
        let fixture = Fixture::new(false, Some(transcribe));
        let (audio, side) = (fixture.voice("att_voice", "voice-3.m4a", "audio/mp4", Some(true)), fixture.open().await);
        fixture.call("side.ask", json!({ "sideId": side, "requestId": "long", "text": "", "attachments": [audio] })).await;
        until("transcription", || signal.borrow().is_some()).await;
        fixture.call("side.stop", json!({ "sideId": side })).await;
        let row = fixture.idle("gw_chat", &side).await["exchanges"][0].clone();
        assert_eq!((&row["status"], &row["error"]), (&json!("stopped"), &json!("cancelled")));
        assert!(signal.borrow().as_ref().unwrap().is_aborted());
        assert_eq!(fixture.sent(), 0);
        fixture.side.close().await;
    });
}

#[test]
fn a_cancelled_cloud_job_stops_the_question() {
    run(async {
        let cancelled =
            vec![Err(JsError::class(&["CloudAsrCancelledError"], "Cloud transcription was stopped")), Err(JsError::new("stopped").with("cancelled", true))];
        let fixture = Fixture::new(false, transcriber(cancelled).0);
        let (audio, side) = (fixture.voice("att_voice", "voice-4.m4a", "audio/mp4", Some(true)), fixture.open().await);
        for request in ["class", "property"] {
            let row = fixture.ask(&side, request, "", std::slice::from_ref(&audio)).await;
            assert_eq!((&row["status"], &row["error"]), (&json!("stopped"), &json!("cancelled")), "{request}");
        }
        assert_eq!(fixture.sent(), 0);
        fixture.side.close().await;
    });
}

#[test]
fn partial_speech_is_marked_within_the_shared_budget() {
    run(async {
        let (transcribe, _) = transcriber(vec![Err(partial_media_transcription_error("第一段内容".into(), vec![2], 3))]);
        let fixture = Fixture::new(false, transcribe);
        let side = fixture.open().await;
        let notes = fixture.file("att_notes", "notes.txt", "text/plain", "x".repeat(SIDE_INLINE_TEXT_LIMIT - 40).as_bytes(), None);
        let audio = fixture.voice("att_voice", "meeting.m4a", "audio/mp4", Some(true));
        assert_eq!(fixture.ask(&side, "gaps", "总结", &[notes, audio]).await["status"], "complete");
        let transcript = fixture.bridge.side.sent.borrow()[0].attachments[1].clone();
        assert_eq!((transcript.kind, transcript.partial, tb_js::string::len16(&transcript.text.unwrap())), ("text", true, 40));
        let full = std::fs::read_to_string(transcript.path).unwrap();
        assert!(full.contains("[Bridge media transcription partial]") && full.contains("第一段内容"), "{full}");
        fixture.side.close().await;
    });
}

#[test]
fn only_recordings_are_transcribed() {
    run(async {
        // Uploaded audio, video and other files keep their binary path.
        let (transcribe, calls) = transcriber(Vec::new());
        let fixture = Fixture::new(true, transcribe);
        let side = fixture.open().await;
        let clip = fixture.voice("att_clip", "clip.mp4", "video/mp4", None);
        assert_eq!(fixture.ask(&side, "clip", "看看", &[clip]).await["status"], "complete");
        let uploads = [
            fixture.voice("att_m4a", "meeting.m4a", "audio/mp4", Some(false)),
            fixture.voice("att_mp3", "podcast.mp3", "audio/mpeg", None),
            fixture.voice("att_named", "voice-1791780593981.wav", "audio/wav", Some(false)),
        ];
        assert_eq!(fixture.ask(&side, "uploads", "keep files", &uploads).await["status"], "complete");
        let others = [fixture.voice("att_pdf", "report.pdf", "application/pdf", Some(true)), fixture.voice("att_video", "clip.mp4", "video/mp4", Some(true))];
        assert_eq!(fixture.ask(&side, "non-audio", "inspect", &others).await["status"], "complete");
        assert!(calls.borrow().is_empty());
        let kinds: Vec<Vec<&str>> = fixture.bridge.side.sent.borrow().iter().map(|input| input.attachments.iter().map(|file| file.kind).collect()).collect();
        assert_eq!(kinds, [vec!["binary"], vec!["binary"; 3], vec!["binary"; 2]]);
        fixture.side.close().await;

        // A text engine refuses them.
        let (transcribe, calls) = transcriber(vec![Ok("旧版客户端录音".into())]);
        let fixture = Fixture::new(false, transcribe);
        let side = fixture.open().await;
        let uploaded = fixture.voice("att_m4a", "interview.m4a", "audio/mp4", Some(false));
        let row = fixture.ask(&side, "text-only", "inspect", &[uploaded]).await;
        assert_eq!((&row["status"], &row["error"]), (&json!("error"), &json!("attachment_unsupported")));
        assert_eq!((calls.borrow().len(), fixture.sent()), (0, 0));
        // Older clients do not flag recordings; the generated name tells.
        let legacy = fixture.voice("att_legacy", "voice-1791780593981.m4a", "audio/mp4", None);
        assert_eq!(fixture.ask(&side, "legacy", "", &[legacy]).await["status"], "complete");
        assert!(fixture.bridge.side.sent.borrow()[0].attachments[0].text.as_ref().unwrap().contains("旧版客户端录音"));
        fixture.side.close().await;

        // Without a transcriber a text engine refuses recordings too.
        let fixture = Fixture::new(false, None);
        let (audio, side) = (fixture.voice("att_voice", "voice-4.m4a", "audio/mp4", Some(true)), fixture.open().await);
        assert_eq!(fixture.ask(&side, "old", "", &[audio]).await["error"], "attachment_unsupported");
        assert_eq!(fixture.sent(), 0);
        fixture.side.close().await;
    });
}

/// The App tools as a side conversation sees them: `app_send_file` and
/// `app_send_batch` read files of the workspace, one receipt per content.
fn app_tools() -> CreateSideTools {
    Rc::new(|input: SideToolsInput| {
        let SideToolsInput { channel, receipts, conversation_id, signal, .. } = input;
        let definition = |name: &str| ToolDefinition { name: name.into(), description: String::new(), input_schema: tb_js::Map::new() };
        AppPlatformTools {
            background_artifact_signal: None,
            codex_background_artifacts: None,
            definitions: Rc::new(["app_send_file", "app_show_widget", "app_send_batch", "app_capability"].map(definition).into()),
            instructions: "main".into(),
            turn_instructions: Some("main".into()),
            execution_instructions: Some("main".into()),
            is_registered: Rc::new(|_| Box::pin(async { Ok(false) })),
            for_session: None,
            register: Rc::new(|_| Box::pin(async { Ok(()) })),
            call: Rc::new(move |call: ToolCall| {
                let (channel, receipts, conversation_id, signal) = (channel.clone(), receipts.clone(), conversation_id.clone(), signal.clone());
                Box::pin(async move {
                    let wanted = call.arguments.arr_prop("artifacts").cloned().unwrap_or_else(|| vec![call.arguments.clone()]);
                    let artifacts = wanted.iter().map(|one| {
                        let path = one.str_prop("path").unwrap();
                        GatewayArtifact {
                            bytes: std::fs::read(path).unwrap().into(),
                            name: tb_js::path::basename(path).to_owned(),
                            mime: "image/png".into(),
                            kind: if one.str_prop("kind") == Some("image") { MediaKind::Image } else { MediaKind::File },
                            caption: one.str_prop("caption").map(str::to_owned),
                        }
                    });
                    let artifacts = artifacts.collect();
                    let caption = call.arguments.str_prop("caption").filter(|_| call.name == "app_send_batch").map(str::to_owned);
                    let batch = ArtifactBatch { conversation_id, message_id: "msg_1".into(), reply_to: None, artifacts, caption, signal, on_activity: None };
                    let many = call.name == "app_send_batch";
                    let send = async move { Ok(if many { channel.send_artifact_batch(batch).await? } else { channel.send_artifact(batch).await? }.into()) };
                    let receipt = receipts.run(&json::stringify(&call.arguments), Box::pin(send)).await?;
                    Ok(match receipt {
                        ReceiptResult::Done(Some(id)) => {
                            ToolCallResult { text: json::stringify(&json!({ "delivered": true, "messageId": id })), is_error: false }
                        }
                        _ => ToolCallResult { text: r#"{"error":"delivery_failed"}"#.into(), is_error: true },
                    })
                })
            }),
        }
    })
}

type Upload = Rc<dyn Fn(usize) -> LocalFuture<'static, Res<String>>>;

/// The App connection of a side conversation.
struct Uploads {
    upload: RefCell<Upload>,
    asked: RefCell<Vec<String>>,
    folders: HashMap<String, String>,
}

impl Uploads {
    fn new(upload: impl Fn(usize) -> LocalFuture<'static, Res<String>> + 'static) -> Rc<Self> {
        Rc::new(Self { upload: RefCell::new(Rc::new(upload)), asked: RefCell::default(), folders: HashMap::new() })
    }
}

#[async_trait(?Send)]
impl SideChannel for Uploads {
    async fn upload_side_artifact(&self, conversation_id: &str, _: &GatewayArtifact, _: &AbortSignal, _: Option<&dyn Fn()>) -> Res<String> {
        let index = self.asked.borrow().len();
        self.asked.borrow_mut().push(conversation_id.to_owned());
        let upload = self.upload.borrow().clone();
        upload(index).await
    }
    async fn conversation_workspace(&self, conversation_id: &str) -> Res<Option<String>> {
        Ok(self.folders.get(conversation_id).cloned())
    }
}

/// The tools of one side question.
struct Delivery {
    tools: AppPlatformTools,
    uploads: Rc<Uploads>,
    published: Rc<RefCell<Vec<Value>>>,
    budget: Rc<SideDeliveryBudget>,
    controller: AbortController,
    file: String,
    temp: Temp,
}

impl Delivery {
    fn new(files: usize, upload: impl Fn(usize) -> LocalFuture<'static, Res<String>> + 'static) -> Self {
        let (temp, uploads) = (Temp::new(), Uploads::new(upload));
        let file = temp.write("workspace/sample.png", "png");
        let (published, budget, controller) = (Rc::<RefCell<Vec<Value>>>::default(), Rc::new(SideDeliveryBudget::default()), AbortController::new());
        budget.files.set(files);
        let receiver = published.clone();
        let input = SideDeliveryInput {
            channel: uploads.clone(),
            state_dir: temp.0.clone(),
            conversation_id: "conversation_a".into(),
            workspace_override: None,
            signal: controller.signal(),
            budget: budget.clone(),
            publish: Rc::new(move |delivery| {
                receiver.borrow_mut().push(delivery);
                Ok(())
            }),
        };
        Self { tools: create_side_delivery_tools(input, &app_tools()), uploads, published, budget, controller, file, temp }
    }

    fn call(&self, name: &str, arguments: Value) -> Promise<ToolCallResult> {
        let call = ToolCall {
            name: name.into(),
            arguments,
            call_id: "one".into(),
            session_id: "side_native".into(),
            abort_signal: AbortController::new().signal(),
            on_activity: None,
        };
        Promise::start((self.tools.call)(call))
    }

    fn image(&self) -> Value {
        json!({ "path": self.file, "kind": "image" })
    }
}

fn uploaded(id: &'static str) -> LocalFuture<'static, Res<String>> {
    Box::pin(async move { Ok(id.to_owned()) })
}

#[test]
fn delivers_only_into_its_side_and_deduplicates() {
    run(async {
        let delivery = Delivery::new(0, |_| uploaded("att_one"));
        let (first, second) = (delivery.call("app_send_file", delivery.image()), delivery.call("app_send_file", delivery.image()));
        let (first, second) = (first.await.unwrap(), second.await.unwrap());
        assert_eq!(first, second);
        let receipt = json::parse(&first.text).unwrap();
        assert_eq!((&receipt["delivered"], &receipt["destination"], &receipt["temporary"]), (&json!(true), &json!("side"), &json!(true)));
        delivery.call("app_send_file", delivery.image()).await.unwrap();
        assert_eq!(*delivery.uploads.asked.borrow(), ["conversation_a"]);
        assert_eq!(
            *delivery.published.borrow(),
            [json!({ "id": "msg_1", "attachments": [{ "type": "image", "attachmentId": "att_one", "title": "sample.png" }] })]
        );
        assert_eq!(delivery.temp.names(""), ["workspace"]);
        assert_eq!((delivery.budget.files.get(), delivery.budget.bytes.get()), (1, 3));
    });
}

#[test]
fn offers_only_the_side_tools() {
    run(async {
        let delivery = Delivery::new(0, |_| uploaded("att_one"));
        let names: Vec<&str> = delivery.tools.definitions.iter().map(|tool| tool.name.as_str()).collect();
        assert_eq!(names, ["app_send_file", "app_send_batch", "app_capability"]);
        let refused = delivery.call("app_show_widget", json!({})).await.unwrap();
        assert_eq!((refused.text.as_str(), refused.is_error), (r#"{"error":"side_tool_unavailable"}"#, true));
        assert!(delivery.uploads.asked.borrow().is_empty() && delivery.published.borrow().is_empty());
        assert!(delivery.tools.instructions.contains("No additional approval"));
        assert_eq!(delivery.call("app_capability", json!({})).await.unwrap().text, delivery.tools.instructions);
        assert!(delivery.tools.turn_instructions.is_none() && delivery.tools.execution_instructions.is_none());
    });
}

#[test]
fn shows_a_single_caption_with_its_file() {
    run(async {
        let (delivery, caption) = (Delivery::new(0, |_| uploaded("att_one")), "说明".repeat(2000));
        delivery.call("app_send_file", json!({ "path": delivery.file, "kind": "image", "caption": caption })).await.unwrap();
        let published = delivery.published.borrow()[0].clone();
        assert_eq!((&published["attachments"][0]["title"], &published["attachments"][0]["caption"]), (&json!("sample.png"), &json!(caption)));
        assert!(published.prop("caption").is_none());
    });
}

#[test]
fn publishes_a_batch_only_after_every_upload() {
    run(async {
        let gate = Deferred::new();
        let waiting = gate.clone();
        let delivery = Delivery::new(0, move |index| if index == 0 { uploaded("att_one") } else { Box::pin(waiting.promise()) });
        let artifacts = json!([{ "path": delivery.file, "kind": "image", "caption": "first" }, { "path": delivery.file, "kind": "file" }]);
        let pending = delivery.call("app_send_batch", json!({ "artifacts": artifacts, "caption": "overview" }));
        until("uploads", || delivery.uploads.asked.borrow().len() == 2).await;
        assert!(delivery.published.borrow().is_empty());
        gate.resolve("att_two".to_owned());
        assert!(!pending.await.unwrap().is_error);
        let expected = json!({ "id": "msg_1", "caption": "overview", "attachments": [
            { "type": "image", "attachmentId": "att_one", "title": "sample.png", "caption": "first" },
            { "type": "file", "attachmentId": "att_two", "name": "sample.png", "size": 3, "mime": "image/png" },
        ] });
        assert_eq!(*delivery.published.borrow(), [expected]);
    });
}

#[test]
fn does_not_publish_partial_uploads_or_late_results() {
    run(async {
        let failed =
            Delivery::new(
                0,
                |index| if index == 0 { uploaded("att_one") } else { Box::pin(async { Err(artifact_upload_error("upload_failed", None, None)) }) },
            );
        let batch = json!({ "artifacts": [{ "path": failed.file, "kind": "image" }, { "path": failed.file, "kind": "file" }] });
        assert!(failed.call("app_send_batch", batch).await.unwrap().is_error);
        assert!(failed.published.borrow().is_empty());
        assert_eq!((failed.budget.bytes.get(), failed.budget.files.get()), (0, 0));

        let gate = Deferred::new();
        let waiting = gate.clone();
        let late = Delivery::new(0, move |_| Box::pin(waiting.promise()));
        let pending = late.call("app_send_file", late.image());
        until("upload", || !late.uploads.asked.borrow().is_empty()).await;
        late.controller.abort();
        gate.resolve("att_late".to_owned());
        assert!(pending.await.unwrap().is_error);
        assert!(late.published.borrow().is_empty());
        assert_eq!(late.call("app_send_file", late.image()).await.unwrap().text, r#"{"error":"turn_ended"}"#);
    });
}

#[test]
fn reserves_capacity_before_parallel_uploads() {
    run(async {
        let gate = Deferred::new();
        let waiting = gate.clone();
        let delivery = Delivery::new(SIDE_DELIVERY_FILES - 1, move |_| Box::pin(waiting.promise()));
        let pending = delivery.call("app_send_file", delivery.image());
        until("upload", || !delivery.uploads.asked.borrow().is_empty()).await;
        assert!(delivery.call("app_send_file", json!({ "path": delivery.file, "kind": "image", "caption": "distinct" })).await.unwrap().is_error);
        gate.resolve("att_one".to_owned());
        assert!(!pending.await.unwrap().is_error);
        assert_eq!(delivery.budget.files.get(), SIDE_DELIVERY_FILES);
    });
}

#[test]
fn delivers_from_the_bots_workspace_into_the_exchange() {
    run(async {
        let temp = Temp::new();
        let (workspace, output) = (temp.directory("custom-project"), temp.write("custom-project/chart.png", "png"));
        temp.write("config.json", json::stringify(&json!({ "engine": "codex", "workspacePath": workspace })));
        let engine = FakeSide::new(move |input| {
            let arguments = json!({ "path": output, "kind": "image" });
            Box::pin(async move {
                let tools = input.app_platform_tools.unwrap();
                let call = ToolCall {
                    name: "app_send_file".into(),
                    arguments,
                    call_id: "custom".into(),
                    session_id: "side".into(),
                    abort_signal: input.abort_signal,
                    on_activity: None,
                };
                let result = (tools.call)(call).await?;
                assert_eq!(json::parse(&result.text).unwrap()["delivered"], true);
                Ok(answer("sent"))
            })
        });
        let capability = SideCapability { read_only: SideReadOnly::Advisory, inherits_tools: true, delivery: true, ..native() };
        let uploads = Uploads::new(|_| uploaded("att_custom"));
        let services = SideServices { channel: Some(uploads.clone()), create_tools: Some(app_tools()), ..SideServices::default() };
        let fixture = Fixture::with(temp, capability, services, engine, Bodies::default());
        // Without the inherited tools an advisory engine is no side at all.
        assert_eq!(fixture.call("side.status", json!({})).await["capability"]["supported"], false);
        let side = fixture.open_in("chat", json!({ "requestId": "open", "tools": "inherited", "delivery": true })).await;
        fixture.call_in("chat", "side.ask", json!({ "sideId": side, "requestId": "ask", "text": "send" })).await;
        let row = fixture.idle("chat", &side).await["exchanges"][0].clone();
        assert_eq!((&row["status"], &row["deliveries"][0]["attachments"][0]["attachmentId"]), (&json!("complete"), &json!("att_custom")));
        assert_eq!(fixture.bridge.opened.borrow()[0].workspace_override.as_ref(), Some(&workspace));
        assert_eq!(uploads.asked.borrow().len(), 1);
        fixture.side.close().await;
    });
}

#[test]
fn a_pinned_conversation_keeps_its_side_when_the_bots_folder_changes() {
    run(async {
        let temp = Temp::new();
        let (alpha, beta) = (temp.directory("alpha"), temp.directory("beta"));
        let config = |folder: &str| json::stringify(&json!({ "engine": "codex", "workspacePath": folder }));
        temp.write("config.json", config(&alpha));
        let uploads = Rc::new(Uploads {
            upload: RefCell::new(Rc::new(|_| uploaded("att_1"))),
            asked: RefCell::default(),
            folders: HashMap::from([("conv_pinned".to_owned(), alpha.clone())]),
        });
        let services = SideServices { channel: Some(uploads), ..SideServices::default() };
        let fixture = Fixture::with(
            temp,
            SideCapability { inherits_tools: true, delivery: true, ..native() },
            services,
            FakeSide::answering("side answer"),
            Bodies::default(),
        );
        let pinned = fixture.open_in("conv_pinned", json!({ "requestId": "open_p" })).await;
        let unpinned = fixture.open_in("conv_unpinned", json!({ "requestId": "open_u" })).await;
        fixture.temp.write("config.json", config(&beta));
        // The capability is that of the conversation's own folder.
        fixture.bridge.asked.borrow_mut().clear();
        fixture.call_in("conv_pinned", "side.status", json!({})).await;
        assert_eq!(*fixture.bridge.asked.borrow(), [Some(alpha)]);
        let asked = fixture.call_in("conv_pinned", "side.ask", json!({ "sideId": pinned, "requestId": "ask_p", "text": "still alive?" })).await;
        assert_eq!(asked["ok"], true);
        assert_eq!(fixture.idle("conv_pinned", &pinned).await["exchanges"][0]["status"], "complete");
        // The effective folder of the other one has changed.
        let read = fixture.call_in("conv_unpinned", "side.read", json!({ "sideId": unpinned })).await;
        assert_eq!(read, json!({ "ok": false, "error": "expired" }));
        fixture.side.close().await;
    });
}

#[test]
fn settings_bindings_and_budgets_are_checked_again() {
    run(async {
        // Other settings close every handle.
        let fixture = Fixture::new(false, None);
        let side = fixture.open().await;
        fixture.temp.write("config.json", r#"{"engine":"claude","locale":"zh","model":"opus"}"#);
        assert_eq!(fixture.call("side.read", json!({ "sideId": side })).await, json!({ "ok": false, "error": "expired" }));
        assert_eq!(fixture.bridge.side.disposed.get(), 1);

        // A session that the main queue has not applied yet is not borrowed.
        let ready = Rc::new(Cell::new(false));
        let asked = ready.clone();
        let binding = Rc::new(move |_| {
            let ready = asked.get();
            Box::pin(async move { Ok(ready) }) as LocalFuture<'static, Res<bool>>
        });
        let gated = GatewaySideSessions::new(fixture.bridge.clone(), &fixture.temp.0, "bot", binding, SideServices::default());
        let opened = gated.call("side.open", scoped("gw_chat", json!({ "requestId": "open" }))).await.unwrap();
        let read = scoped("gw_chat", json!({ "sideId": opened["view"]["id"] }));
        let failed = loop {
            let view = gated.call("side.read", read.clone()).await.unwrap()["view"].clone();
            if view["phase"] != "preparing" {
                break view;
            }
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        };
        assert_eq!((&failed["phase"], &failed["error"]), (&json!("error"), &json!("no_main_session")));
        assert_eq!(fixture.bridge.opened.borrow().len(), 1);
        gated.close().await;

        // Neither the engine nor its usage is touched once the budget is spent.
        fixture.temp.write("config.json", r#"{"engine":"claude","locale":"zh","budgetUsd":1}"#);
        fixture.temp.write("usage.json", r#"{"totalInputTokens":1,"totalOutputTokens":1,"totalCachedTokens":0,"totalCostUsd":1.5,"requestCount":1,"lastUpdatedAt":"2026-01-01T00:00:00.000Z"}"#);
        let side = fixture.open_in("gw_chat", json!({ "requestId": "again" })).await;
        let row = fixture.ask(&side, "ask", "one more", &[]).await;
        assert_eq!((&row["status"], &row["error"]), (&json!("error"), &json!("budget_exhausted")));
        assert_eq!(fixture.sent(), 0);

        // A request that is no request is an error, not a reply.
        assert!(fixture.side.call("side.read", json!({ "sideId": "x" })).await.unwrap_err().is("ZodError"));
        fixture.side.close().await;
    });
}

#[test]
fn a_side_turn_leaves_only_its_usage_and_a_neutral_event() {
    run(async {
        let fixture = Fixture::new(false, None);
        let side = fixture.open().await;
        fixture.ask(&side, "ask", "a very private question", &[]).await;
        let mut stored = String::new();
        for name in fixture.temp.names("") {
            stored += &std::fs::read_to_string(fixture.temp.path(&name)).unwrap_or_default();
        }
        assert!(stored.contains(r#""detail":"/side""#) && stored.contains(r#""command":"side""#), "{stored}");
        assert!(!stored.contains("private question") && !stored.contains("answer\""), "{stored}");
        fixture.side.close().await;
    });
}

#[test]
fn downloads_with_the_bots_own_credentials() {
    run(async {
        let hub = Connected::new("codex", &[], |_, _| Some(Value::Null)).await;
        let download = instance_attachment_download(&hub.bot.transport).unwrap();
        // The Hub of the test speaks only WebSocket; a plain request fails and
        // tells nothing about where it went.
        let failed = download("att/1".into(), AbortController::new().signal()).await.map(drop).unwrap_err();
        assert!(!message(&failed).contains("127.0.0.1"), "{failed:?}");
    });
}

#[test]
fn downloads_stream_the_hubs_answer() {
    run(async {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/instance", listener.local_addr().unwrap());
        let requests: Rc<RefCell<Vec<String>>> = Rc::default();
        let seen = requests.clone();
        spawn(async move {
            for reply in [
                "HTTP/1.1 200 OK\r\ncontent-length: 5\r\nconnection: close\r\n\r\nhello",
                "HTTP/1.1 404 Not Found\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}",
            ] {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut head = vec![0; 4096];
                let length = stream.read(&mut head).await.unwrap();
                seen.borrow_mut().push(String::from_utf8_lossy(&head[..length]).to_lowercase());
                stream.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        let bot = support::Bot::new(&url);
        let download = instance_attachment_download(&bot.transport).unwrap();
        let signal = AbortController::new().signal();
        let body: Vec<Res<Bytes>> = futures_util::StreamExt::collect(download("att/1".into(), signal.clone()).await.unwrap()).await;
        let body: Vec<u8> = body.into_iter().flat_map(|piece| piece.unwrap().to_vec()).collect();
        assert_eq!(body, b"hello");
        let failed = download("att_2".into(), signal).await.map(drop).unwrap_err();
        assert_eq!(message(&failed), "attachment_unavailable");
        let first = requests.borrow()[0].clone();
        assert!(first.starts_with("get /api/instance/attachments/att%2f1 http/1.1"), "{first}");
        assert!(first.contains(&format!("authorization: {}", bot.transport.auth_header()).to_lowercase()), "{first}");
    });
}
