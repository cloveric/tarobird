//! `pi-default-order.test.ts`: Bot defaults and later conversation choices.
use std::cell::Cell;
use std::rc::Rc;

use tb_engine_api::{IsCurrentSession, PiLiveSession};
use tb_js::{Value, json};

use crate::common::*;

struct Fixture {
    r: Rig,
    id: String,
    live: Rc<dyn PiLiveSession>,
}

fn yes() -> IsCurrentSession {
    Rc::new(|| Box::pin(async { Ok(true) }))
}

async fn fixture() -> Fixture {
    let r = Setup { bridge: false, ..Setup::default() }.config(config("fakeprov/dup-model", "")).native_default(None).rig().await;
    let id = r.session().await;
    r.say(&id, "initial").await;
    let live = r.native().get_live_session(&id).unwrap();
    Fixture { r, id, live }
}

impl Fixture {
    fn config(&self, model: &str, effort: &str) {
        self.r.write_config(config(model, effort));
    }

    async fn send(&self, text: &str) -> String {
        self.r.say(&self.id, text).await.text
    }

    async fn level(&self, level: Option<&str>) {
        self.live.set_thinking_level(level, yes()).await.unwrap();
    }

    async fn model(&self, provider: &str, model: &str) {
        self.live.set_model(Some((provider.into(), model.into())), yes()).await.unwrap();
    }

    /// `provider/model level`
    async fn now(&self) -> String {
        let state: Value = self.live.get_state().await.unwrap();
        let text = |value: &Value| value.as_str().unwrap().to_owned();
        format!("{}/{} {}", text(&state["model"]["provider"]), text(&state["model"]["modelId"]), text(&state["thinkingLevel"]))
    }

    fn prompts(&self) -> usize {
        self.r.pi().sent("prompt").len()
    }
}

#[test]
fn retains_a_newer_thinking_choice_until_that_bot_default_changes_again() {
    run(async {
        let f = fixture().await;
        f.config("fakeprov/dup-model", "low");
        f.level(Some("high")).await;
        f.send("next").await;
        f.send("next").await;
        assert_eq!(f.now().await, "fakeprov/dup-model high");
        f.config("fakeprov/dup-model", "medium");
        f.send("next").await;
        assert_eq!(f.now().await, "fakeprov/dup-model medium");
    });
}

#[test]
fn retains_a_newer_model_choice_until_that_bot_default_changes_again() {
    run(async {
        let f = fixture().await;
        f.config("fakeprov2/dup-model", "");
        f.model("fakeprov", "plain-model").await;
        f.send("next").await;
        f.send("next").await;
        assert!(f.now().await.starts_with("fakeprov/plain-model "));
        f.config("fakeprov/dup-model", "");
        f.send("next").await;
        assert!(f.now().await.starts_with("fakeprov/dup-model "));
    });
}

#[test]
fn acknowledges_only_the_chosen_field() {
    run(async {
        // Including a choice already in place.
        let f = fixture().await;
        f.config("fakeprov2/dup-model", "low");
        f.model("fakeprov", "dup-model").await;
        f.send("next").await;
        assert_eq!(f.now().await, "fakeprov/dup-model low");

        let f = fixture().await;
        f.config("fakeprov2/dup-model", "low");
        f.level(Some("high")).await;
        f.send("next").await;
        assert_eq!(f.now().await, "fakeprov2/dup-model high");
    });
}

#[test]
fn does_not_acknowledge_a_default_after_a_rejected_conversation_choice() {
    run(async {
        let f = fixture().await;
        f.config("fakeprov/dup-model", "low");
        refused(f.live.set_thinking_level(Some("max"), yes()).await);
        f.send("next").await;
        assert_eq!(f.now().await, "fakeprov/dup-model low");
    });
}

#[test]
fn does_not_consume_a_bot_default_saved_while_the_explicit_native_change_is_in_flight() {
    run(async {
        let f = fixture().await;
        f.config("fakeprov/dup-model", "low");
        let (checks, path) = (Rc::new(Cell::new(0)), f.r.config_path.clone());
        let check: IsCurrentSession = Rc::new(move || {
            checks.set(checks.get() + 1);
            // First check admits the choice. The next one guards its native write.
            if checks.get() == 2 {
                write(&path, r#"{"engine":"pi","approvalMode":"bypass","model":"fakeprov/dup-model","effort":"medium"}"#);
            }
            Box::pin(async { Ok(true) })
        });
        f.live.set_thinking_level(Some("high"), check).await.unwrap();
        assert_eq!(f.now().await, "fakeprov/dup-model high");
        f.send("next").await;
        assert_eq!(f.now().await, "fakeprov/dup-model medium");
    });
}

#[test]
fn resetting_thinking_follows_the_current_bot_effort_without_moving_the_conversation_model() {
    run(async {
        let f = fixture().await;
        f.model("fakeprov2", "dup-model").await;
        f.level(Some("high")).await;
        f.config("fakeprov/dup-model", "low");
        f.level(None).await;
        f.send("next").await;
        assert_eq!(f.now().await, "fakeprov2/dup-model low");
    });
}

#[test]
fn a_model_or_thinking_command_recovers_an_incompatible_bot_effort() {
    run(async {
        for command in ["/model fakeprov/dup-model", "/thinking off"] {
            let f = fixture().await;
            f.send("/model fakeprov/plain-model").await;
            f.config("fakeprov/dup-model", "high");
            f.r.fails(&f.id, &message("next")).await;
            let prompts = f.prompts();
            contains(&f.send("/session").await, "Bot defaults could not be applied");
            contains(&f.send(command).await, "Bot defaults could not be applied");
            assert_eq!(f.prompts(), prompts);
            f.send("recovered").await;
            assert_eq!(f.prompts(), prompts + 1);
        }
    });
}

#[test]
fn does_not_turn_an_incompatible_default_into_a_model_prompt_or_extension_command_bypass() {
    run(async {
        let f = fixture().await;
        f.send("/model fakeprov/plain-model").await;
        f.config("fakeprov/dup-model", "high");
        let prompts = f.prompts();
        for text in ["ordinary message", "/session arguments", "/extension-command"] {
            f.r.fails(&f.id, &message(text)).await;
        }
        assert_eq!(f.prompts(), prompts);
    });
}

#[test]
fn does_not_bypass_unreadable_execution_configuration_for_recovery_commands() {
    run(async {
        let f = fixture().await;
        let before = f.r.pi().received().len();
        // Configuration validation must still precede every control, even a local one.
        write(&f.r.config_path, "{malformed configuration");
        for text in ["/model fakeprov2/dup-model", "/thinking off", "/session"] {
            f.r.fails(&f.id, &message(text)).await;
        }
        let later = f.r.pi().received().split_off(before);
        let writes = [json!("prompt"), json!("set_model"), json!("set_thinking_level")];
        assert!(later.iter().all(|command| !writes.contains(&command["type"])), "{later:?}");
    });
}
