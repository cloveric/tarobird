//! A steer for the session's goal reaches only the round that runs for it.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use async_trait::async_trait;
use tb_engine_api::{EngineAdapter, SteerInput};
use tb_js::{AbortSignal, Res, Value, bail};

use super::super::state::{GoalWatcher, Owner};
use super::super::{DeepSeekHarnessAdapter, DeepSeekHarnessAdapterOptions, DeepSeekHarnessGateway};
use crate::deepseek_app_tools::{DeepSeekPromptSteer, DeepSeekSteerInput, DeepSeekSteerTarget};
use crate::deepseek_harness_protocol::{ProtocolHandlers, Receipt, ReplyError};
use crate::testing::run;

struct Gateway {
    steers: Cell<bool>,
    answer: Cell<DeepSeekPromptSteer>,
    steered: RefCell<Vec<DeepSeekSteerInput>>,
}

#[async_trait(?Send)]
impl DeepSeekHarnessGateway for Gateway {
    fn steers_prompts(&self) -> bool {
        self.steers.get()
    }
    async fn steer_prompt(&self, input: DeepSeekSteerInput) -> Res<DeepSeekPromptSteer> {
        self.steered.borrow_mut().push(input);
        Ok(self.answer.get())
    }
    async fn connect(&self, _: ProtocolHandlers) -> Res {
        Ok(())
    }
    async fn request(&self, method: &str, _: Value, _: Option<&AbortSignal>) -> Res<Value> {
        bail!("unexpected {method}")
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

#[test]
fn a_steer_for_the_goal_reaches_only_its_running_round() {
    run(async {
        let gateway = Rc::new(Gateway { steers: Cell::new(true), answer: Cell::new(DeepSeekPromptSteer::Accepted), steered: RefCell::default() });
        let adapter = DeepSeekHarnessAdapter::new(DeepSeekHarnessAdapterOptions::new(gateway.clone(), "/workspace"));
        let own = &adapter.0;
        let steer = async |text: &str| {
            let input = SteerInput { media: Vec::new(), text: text.into(), throw_on_error: true, on_outcome: None, native_input: None };
            adapter.steer_goal_turn("s", input).await
        };
        let refusal = async || steer("refused").await.unwrap_err().get_str("reason").unwrap();
        assert_eq!((adapter.supports_goal_steering("s"), refusal().await.as_str()), (false, "stale"));

        let watcher = Rc::new(GoalWatcher::new(Owner::Goal, "s", "/workspace".into(), None, None));
        watcher.goal_id.replace(Some("goal-a".into()));
        own.goal_watchers.borrow_mut().insert("s".into(), watcher.clone());
        for turn in [2, 5] {
            // Between two rounds, then in one.
            assert_eq!((adapter.supports_goal_steering("s"), refusal().await.as_str()), (false, "stale"));
            own.with_routing("s", |routing| routing.open_turn = Some(turn));
            assert!(!adapter.supports_goal_steering("s"), "the open turn may be that of a message");
            watcher.active_turns.borrow_mut().insert(turn);
            assert!(adapter.supports_goal_steering("s") && steer("new direction").await.unwrap());
            let sent = gateway.steered.borrow().last().unwrap().clone();
            assert!(matches!(sent.target, DeepSeekSteerTarget::Goal(id) if id == "goal-a"));
            assert_eq!((sent.expected_turn, sent.text.as_str()), (turn, "new direction"));
            watcher.active_turns.borrow_mut().clear();
            own.with_routing("s", |routing| routing.open_turn = None);
        }

        own.with_routing("s", |routing| routing.open_turn = Some(7));
        watcher.active_turns.borrow_mut().insert(7);
        gateway.answer.set(DeepSeekPromptSteer::Stale);
        assert_eq!(refusal().await, "stale", "the plugin has the last word");
        gateway.steers.set(false);
        assert_eq!((adapter.supports_goal_steering("s"), refusal().await.as_str()), (false, "unsupported"));
        gateway.steers.set(true);
        own.recovering.set(true);
        assert_eq!((adapter.supports_goal_steering("s"), refusal().await.as_str()), (false, "not_ready"));
        own.recovering.set(false);
        watcher.abort.abort();
        assert_eq!((adapter.supports_goal_steering("s"), refusal().await.as_str()), (false, "stale"));
        assert_eq!(gateway.steered.borrow().len(), 3);
    });
}
