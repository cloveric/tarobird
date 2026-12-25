//! Ported from `tests/core-managed-card.test.ts` and
//! `tests/core-known-chats.test.ts`, and the rules of `steer-split.ts` and
//! `teamwork-question.ts`.
mod common;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use async_trait::async_trait;
use common::Folder;
use tb_cards::known_chats::CoreKnownChatStore;
use tb_cards::managed_card::{send_managed_card, settle_then_update_managed_card, update_managed_card};
use tb_cards::steer_split::{SteerSplit, create_steer_split_coordinator};
use tb_cards::teamwork_question::{TeamworkAutonomousTurnContext, get_teamwork_autonomous_turn, register_teamwork_autonomous_turn};
use tb_core_api::*;
use tb_engine_api::{NativeInputProgress, NativeInputState, SteeringApplication};
use tb_js::json::{Value, json};
use tb_js::promise::LocalFuture;
use tb_js::{JsError, Res, time};
use tb_media::message_normalizer::ChatMode;
use tb_protocol::teamwork::TeamworkQuestionPolicy;

/// Every call takes `delay_ms`, and fails with the next of `failures`.
#[derive(Default)]
struct App {
    calls: RefCell<Vec<Value>>,
    delays: RefCell<Vec<u64>>,
    failures: RefCell<Vec<Option<&'static str>>>,
}

impl App {
    async fn answer(&self) -> Res {
        let delay = self.delays.borrow_mut().pop().unwrap_or(0);
        if delay > 0 {
            time::sleep(delay).await;
        }
        match self.failures.borrow_mut().pop().flatten() {
            Some(message) => Err(JsError::new(message)),
            None => Ok(()),
        }
    }
}

#[async_trait(?Send)]
impl CoreChannel for App {
    async fn send(&self, to: &str, input: SendInput, options: SendOptions) -> Res<MessageId> {
        let SendInput::Card(card) = input else { panic!("not a card") };
        self.answer().await?;
        self.calls.borrow_mut().push(json!(["send", to, card.body, options.reply_to]));
        Ok("msg_native".to_owned())
    }
    async fn update_card(&self, message_id: &str, card: Card, _run_plan_refresh: bool) -> Res {
        self.answer().await?;
        self.calls.borrow_mut().push(json!(["update", message_id, card.body]));
        Ok(())
    }
    async fn recall_message(&self, _message_id: &str) -> Res {
        unreachable!()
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

#[test]
fn managed_cards_are_updated_in_order() {
    common::paused(async {
        let app = Rc::new(App::default());
        let channel: Channel = app.clone();
        let options = SendOptions { reply_to: Some("msg_src".to_owned()), ..SendOptions::default() };
        let handle = send_managed_card(&channel, "chat", json!({ "v": 0 }).into(), options).await.unwrap().unwrap();
        assert_eq!((handle.0.message_id.as_str(), handle.0.sequence.get()), ("msg_native", 0));

        // The first update is slower and still arrives first.
        app.delays.replace(vec![5, 60]);
        let (first, second) = tokio::join!(
            update_managed_card(&channel, &handle, json!({ "v": 1 }).into(), false),
            update_managed_card(&channel, &handle, json!({ "v": 2 }).into(), false)
        );
        assert!(first && second);
        assert_eq!(handle.0.sequence.get(), 2);
        assert_eq!(
            *app.calls.borrow(),
            [json!(["send", "chat", { "v": 0 }, "msg_src"]), json!(["update", "msg_native", { "v": 1 }]), json!(["update", "msg_native", { "v": 2 }])]
        );

        // The sequence advances for an update that fails, too.
        app.failures.replace(vec![None, Some("rejected")]);
        assert!(!update_managed_card(&channel, &handle, json!({ "v": "full" }).into(), false).await);
        assert!(update_managed_card(&channel, &handle, json!({ "v": "compact" }).into(), false).await);
        assert_eq!(handle.0.sequence.get(), 4);
    });
}

#[test]
fn an_update_has_its_place_when_it_is_called() {
    common::paused(async {
        let app = Rc::new(App::default());
        let (channel, handle): (Channel, _) = (app.clone(), ManagedCard::new("m"));
        let update = |number: i64| update_managed_card(&channel, &handle, json!(number).into(), false);
        // Awaited in another order, or never.
        app.delays.replace(vec![5, 5, 5, 60]);
        let (first, second, third) = (update(1), update(2), update(3));
        drop(second);
        settle_then_update_managed_card(&channel, &handle, json!(4).into(), None);
        assert!(third.await && first.await && update(5).await);
        assert_eq!(*app.calls.borrow(), [1, 2, 3, 4, 5].map(|number| json!(["update", "m", number])));
    });
}

#[test]
fn a_failed_send_has_no_card_but_a_stop_is_not_hidden() {
    common::paused(async {
        let app = Rc::new(App::default());
        let channel: Channel = app.clone();
        app.failures.replace(vec![Some("gateway_stopped"), Some("upload failed")]);
        assert!(send_managed_card(&channel, "chat", json!({}).into(), SendOptions::default()).await.unwrap().is_none());
        assert_eq!(send_managed_card(&channel, "chat", json!({}).into(), SendOptions::default()).await.err().unwrap().message(), "gateway_stopped");
    });
}

#[test]
fn a_settled_update_reports_only_its_failure() {
    common::paused(async {
        let app = Rc::new(App::default());
        let (channel, handle, failed): (Channel, _, _) = (app.clone(), ManagedCard::new("m"), Rc::new(Cell::new(0)));
        let on_failure = || {
            let failed = failed.clone();
            let on_failure: Box<dyn FnOnce() -> LocalFuture<'static, Res>> = Box::new(move || {
                failed.set(failed.get() + 1);
                Box::pin(async { Err(JsError::new("ignored")) })
            });
            Some(on_failure)
        };
        settle_then_update_managed_card(&channel, &handle, json!({ "v": 1 }).into(), on_failure());
        common::settle().await;
        assert_eq!((app.calls.borrow().len(), failed.get()), (1, 0));
        app.failures.replace(vec![Some("rejected")]);
        settle_then_update_managed_card(&channel, &handle, json!({ "v": 2 }).into(), on_failure());
        common::settle().await;
        assert_eq!((app.calls.borrow().len(), failed.get()), (1, 1));
    });
}

#[test]
fn a_damaged_known_chat_file_is_put_aside() {
    common::run(async {
        let folder = Folder::new();
        let file = folder.0.join("known-chats.json");
        std::fs::write(&file, "{not json").unwrap();
        let store = CoreKnownChatStore::new(folder.path());
        assert!(store.list(50).await.unwrap().is_empty());
        let aside = || std::fs::read_dir(&folder.0).unwrap().filter(|entry| entry.as_ref().unwrap().file_name().to_string_lossy().contains("corrupt")).count();
        assert_eq!((aside(), file.exists()), (1, false));
        // A valid file written afterwards stays.
        let chat = json!({ "chatId": "c", "conversationKey": "lark:c", "bridgeChatId": 1, "bridgeAccessChatId": 1, "chatType": "group", "label": "Team", "lastSeenAt": "2026-01-01T00:00:00.000Z" });
        std::fs::write(&file, json!({ "schemaVersion": 2, "chats": [chat] }).to_string()).unwrap();
        assert_eq!(store.get("lark:c").await.unwrap().unwrap().label, "Team");
        assert_eq!((aside(), file.exists()), (1, true));
    });
}

struct Engine(bool);

#[async_trait(?Send)]
impl CoreBridge for Engine {
    async fn handle_authorized_message(&self, _input: TurnInput) -> Res<TurnResponse> {
        unreachable!()
    }
    fn supports_steer_outcome(&self) -> bool {
        self.0
    }
}

#[derive(Default)]
struct Steer {
    splits: Rc<Cell<usize>>,
    current: Rc<Cell<bool>>,
    reports: Rc<Cell<usize>>,
}

impl Steer {
    fn coordinator(&self, reports_adoption: bool, message_mode: bool) -> Rc<tb_cards::steer_split::SteerSplitCoordinator> {
        self.current.set(true);
        let (splits, current, outcomes, progress) = (self.splits.clone(), self.current.clone(), self.reports.clone(), self.reports.clone());
        create_steer_split_coordinator(SteerSplit {
            bridge: Rc::new(Engine(reports_adoption)),
            is_current_turn: Rc::new(move || current.get()),
            split_run_card: Some(Rc::new(move |anchor| {
                assert!(anchor.is_none());
                // The swap itself must not wait for anything.
                splits.set(splits.get() + 1);
                Box::pin(async {
                    time::sleep(50).await;
                    Err(JsError::new("split failed"))
                })
            })),
            split_anchor: None,
            message_mode,
            report_outcome: Some(Rc::new(move |_| outcomes.set(outcomes.get() + 1))),
            report_native_progress: Some(Rc::new(move |_| progress.set(progress.get() + 1))),
        })
    }
}

#[test]
fn a_reply_card_splits_where_the_engine_takes_the_input() {
    let applied = || SteeringApplication::Applied { via: "fold".to_owned() };
    let progress = |state| NativeInputProgress { state, reason: None };
    common::paused(async move {
        // Without reports: when the call returns, and the caller sees the failure.
        let steer = Steer::default();
        let coordinator = steer.coordinator(false, false);
        assert_eq!(coordinator.on_accepted().await.unwrap_err().message(), "split failed");
        coordinator.on_outcome(applied(), None);
        assert_eq!((steer.splits.get(), steer.reports.get()), (1, 1));

        // With reports: at once with the report, once, and accepted waits for it.
        let steer = Steer::default();
        let coordinator = steer.coordinator(true, false);
        coordinator.on_accepted().await.unwrap();
        assert_eq!(steer.splits.get(), 0);
        coordinator.on_outcome(applied(), None);
        coordinator.on_outcome(SteeringApplication::Absorbed, Some(true));
        assert_eq!(steer.splits.get(), 1);
        assert!(coordinator.on_accepted().await.is_err());

        // Dropped, found out late, queued, or of an earlier turn: never.
        let steer = Steer::default();
        let coordinator = steer.coordinator(false, false);
        coordinator.on_outcome(SteeringApplication::Dropped { reason: "stopped".to_owned() }, None);
        coordinator.on_outcome(applied(), Some(false));
        coordinator.on_native_progress(progress(NativeInputState::Queued));
        coordinator.on_accepted().await.unwrap();
        steer.current.set(false);
        coordinator.on_outcome(applied(), None);
        assert_eq!((steer.splits.get(), steer.reports.get()), (0, 4));

        // A message waits for its own receipt whatever the engine reports.
        let steer = Steer::default();
        let coordinator = steer.coordinator(false, true);
        coordinator.on_accepted().await.unwrap();
        assert_eq!(steer.splits.get(), 0);
        coordinator.on_native_progress(progress(NativeInputState::Received));
        assert_eq!(steer.splits.get(), 1);
    });
}

#[test]
fn an_autonomous_turn_is_known_while_it_runs() {
    let turn = |run: &str| TeamworkAutonomousTurnContext {
        run_id: run.to_owned(),
        node_id: "n".to_owned(),
        policy: TeamworkQuestionPolicy::AutoResolve,
        goal: None,
        upstream_summary: None,
        node_label: None,
        started_at: 0,
    };
    let run = || get_teamwork_autonomous_turn(Some("k"), Some("m")).map(|turn| turn.run_id.clone());
    let first = register_teamwork_autonomous_turn("k", "m", turn("first"));
    let second = register_teamwork_autonomous_turn("k", "m", turn("second"));
    drop(first);
    assert_eq!(run().as_deref(), Some("second"));
    assert!(get_teamwork_autonomous_turn(Some("k"), None).is_none() && get_teamwork_autonomous_turn(Some(""), Some("m")).is_none());
    drop(second);
    assert_eq!(run(), None);
}
