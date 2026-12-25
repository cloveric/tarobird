//! `pi-rpc-adapter.test.ts`: model and thinking scope.
use std::cell::Cell;

use tb_engine_api::{Effort, EngineOverride};
use tb_engine_kit::Env;
use tb_engine_pi::pi_native_types::{PI_NATIVE_REJECTED, PI_NATIVE_UNCERTAIN};
use tb_engine_pi::pi_session_store::{PiSessionStore, PiSessionStoreOptions, pi_bot_default_fingerprint};
use tb_js::json;

use crate::common::*;

fn chosen(source: &'static str, model: &str, level: &str) -> (&'static str, String, String) {
    (source, model.to_owned(), level.to_owned())
}

async fn set_model(r: &Rig, id: &str, provider: &str, model: &str) {
    r.native().set_model(id, choice(provider, model)).await.unwrap();
}

/// Native Pi's set_model consults per-model/defaultThinkingLevel before clamping.
fn resets_thinking() -> Script {
    script().on_command(|command, pi| {
        if command["type"] == "set_model" {
            pi.set("thinkingLevel", "low");
        }
        false
    })
}

fn reason(error: &tb_js::JsError) -> String {
    error.get_str("reason").unwrap_or_default()
}

#[test]
fn applies_the_bot_default_once_keeps_a_choice_and_reapplies_only_when_the_default_changes() {
    run(async {
        let r = Setup::default().config(config("fakeprov2/dup-model", "low")).rig().await;
        let id = r.session().await;
        r.say(&id, "one").await;
        let pi = r.pi();
        assert_eq!(models(&pi), ["fakeprov2/dup-model"]);
        assert_eq!(levels(&pi), ["low"]);
        assert_eq!(r.chosen(&id).await.0, "bot-default");
        set_model(&r, &id, "fakeprov", "plain-model").await;
        r.say(&id, "two").await;
        assert_eq!(models(&pi), ["fakeprov2/dup-model", "fakeprov/plain-model"]);
        assert_eq!(r.chosen(&id).await, chosen("session", "fakeprov/plain-model", "off"));
        r.write_config(config("fakeprov/dup-model", ""));
        r.say(&id, "three").await;
        assert_eq!(models(&pi).last().unwrap(), "fakeprov/dup-model");
        assert_eq!(r.chosen(&id).await.0, "bot-default");
    });
}

#[test]
fn changing_only_one_bot_field_preserves_the_conversations_other_choice() {
    run(async {
        let r = Setup::default().config(config("fakeprov2/dup-model", "low")).rig().await;
        let id = r.session().await;
        r.say(&id, "one").await;
        set_model(&r, &id, "fakeprov", "dup-model").await;
        r.write_config(config("fakeprov2/dup-model", "high"));
        r.say(&id, "two").await;
        assert_eq!(r.chosen(&id).await, chosen("session", "fakeprov/dup-model", "high"));
        r.native().set_thinking_level(&id, Some("low")).await.unwrap();
        r.write_config(config("fakeprov/dup-model", "high"));
        r.say(&id, "three").await;
        assert_eq!(r.chosen(&id).await, chosen("bot-default", "fakeprov/dup-model", "low"));
        r.write_config(config("", "high"));
        r.say(&id, "clear model default").await;
        let (source, _, level) = r.chosen(&id).await;
        assert_eq!((source, level.as_str()), ("native", "low"));
    });
}

#[test]
fn retains_bot_thinking_when_a_model_switch_applies_pis_own_different_default() {
    run(async {
        let r = Setup::pi(resets_thinking()).config(config("fakeprov/dup-model", "high")).rig().await;
        let id = r.session().await;
        r.say(&id, "one").await;
        r.write_config(config("fakeprov2/dup-model", "high"));
        r.say(&id, "change only model").await;
        assert_eq!(r.chosen(&id).await, chosen("bot-default", "fakeprov2/dup-model", "high"));
        r.write_config(config("", "high"));
        r.say(&id, "clear only model").await;
        let (source, _, level) = r.chosen(&id).await;
        assert_eq!((source, level.as_str()), ("native", "high"));
    });
}

#[test]
fn retains_a_supported_conversation_thinking_choice_across_model_switches_and_reports_clamping() {
    run(async {
        let r = Setup::pi(resets_thinking()).config(config("fakeprov/dup-model", "high")).rig().await;
        let id = r.session().await;
        r.say(&id, "one").await;
        r.native().set_thinking_level(&id, Some("medium")).await.unwrap();
        r.write_config(config("fakeprov2/dup-model", "high"));
        r.say(&id, "change only model").await;
        assert_eq!(r.chosen(&id).await.2, "medium");
        let notices = r.notices(&id);
        r.write_config(config("fakeprov/plain-model", "high"));
        r.say(&id, "model without reasoning").await;
        assert_eq!(r.chosen(&id).await.2, "off");
        let text = "The new Pi model does not support the conversation's medium thinking level; Pi selected off.";
        assert_eq!(*notices.borrow(), [("warning".to_owned(), text.to_owned())]);
    });
}

#[test]
fn keeps_rejecting_an_unsupported_retained_bot_thinking_default_until_the_owner_corrects_it() {
    run(async {
        let r = Setup::default().config(config("fakeprov/dup-model", "high")).rig().await;
        let id = r.session().await;
        r.say(&id, "one").await;
        r.write_config(config("fakeprov/plain-model", "high"));
        assert_eq!(reason(&r.fails(&id, &message("unsupported")).await), "thinking-unsupported");
        let stored = r.record(&id);
        assert_eq!(stored["appliedBotModelDefault"], pi_bot_default_fingerprint(Some("fakeprov/dup-model"), None));
        assert_eq!((&stored["botDefaultThinking"], &stored["thinkingBeforeBotDefault"]), (&json!("high"), &json!("medium")));
        assert!(models(&r.pi()).is_empty(), "reject before any model mutation");
        assert_eq!(r.chosen(&id).await.1, "fakeprov/dup-model");
        assert_eq!(reason(&r.fails(&id, &message("still unsupported")).await), "thinking-unsupported");
        assert_eq!(r.pi().sent("prompt").len(), 1);
        r.write_config(config("fakeprov/plain-model", "off"));
        r.say(&id, "corrected").await;
        assert_eq!(r.chosen(&id).await.2, "off");
    });
}

#[test]
fn reapplies_retained_bot_thinking_after_an_uncertain_model_write_landed_in_the_resumed_process() {
    run(async {
        let r = Setup::each(|index, _| {
            if index > 0 {
                return Script { model: Some(model("fakeprov2", "dup-model")), ..script().level("low") };
            }
            let fail_read = Cell::new(false);
            script().on_command(move |command, pi| {
                if command["type"] == "set_model" && command["provider"] == "fakeprov2" {
                    pi.set("model", model("fakeprov2", "dup-model"));
                    pi.set("thinkingLevel", "low");
                    pi.respond(command, model("fakeprov2", "dup-model"));
                    fail_read.set(true);
                    return true;
                }
                let fails = command["type"] == "get_state" && fail_read.replace(false);
                if fails {
                    pi.fail(command, "State read failed");
                }
                fails
            })
        })
        .config(config("fakeprov/dup-model", "high"))
        .rig()
        .await;
        let id = r.session().await;
        r.say(&id, "one").await;
        r.write_config(config("fakeprov2/dup-model", "high"));
        assert!(r.fails(&id, &message("uncertain")).await.is(PI_NATIVE_UNCERTAIN));
        // Replace the fenced process; its native session already has the new model.
        r.native().set_project_trust(&id, "no").await.unwrap();
        r.say(&id, "recovered").await;
        assert!(models(&r.pi()).is_empty());
        assert_eq!(r.chosen(&id).await.2, "high");
        r.write_config(config("fakeprov2/dup-model", ""));
        r.say(&id, "clear effort").await;
        assert_eq!(r.chosen(&id).await.2, "medium");
    });
}

#[test]
fn rejects_an_incompatible_pi_default_before_clearing_the_bot_model() {
    run(async {
        let setup = Setup::default().config(config("fakeprov2/dup-model", "high")).native_default(Some(("fakeprov", "plain-model", "off")));
        let r = setup.rig().await;
        let id = r.session().await;
        r.say(&id, "one").await;
        r.write_config(config("", "high"));
        assert_eq!(reason(&r.fails(&id, &message("clear model")).await), "thinking-unsupported");
        assert_eq!(models(&r.pi()), ["fakeprov2/dup-model"]);
        assert_eq!(r.chosen(&id).await.2, "high");
        assert_eq!(reason(&r.fails(&id, &message("retry")).await), "thinking-unsupported");
    });
}

#[test]
fn clears_a_bot_model_default_without_imposing_thinking_on_a_conversation_owned_model() {
    run(async {
        let r = Setup::default().config(config("fakeprov/dup-model", "high")).rig().await;
        let id = r.session().await;
        r.say(&id, "one").await;
        set_model(&r, &id, "fakeprov", "plain-model").await;
        r.write_config(config("", "high"));
        r.say(&id, "clear unrelated default").await;
        assert_eq!(r.chosen(&id).await, chosen("session", "fakeprov/plain-model", "off"));
        r.say(&id, "next turn").await;
        assert_eq!(models(&r.pi()), ["fakeprov/plain-model"]);
    });
}

#[test]
fn migrates_unchanged_legacy_default_fingerprints_without_replaying_over_conversation_choices() {
    run(async {
        let r = Setup::default().config(config("fakeprov2/dup-model", "low")).rig().await;
        let id = r.session().await;
        let store = PiSessionStore::new(PiSessionStoreOptions { state_dir: r.state_dir.clone(), child_env: Env::new(), home_dir: None });
        let legacy = pi_bot_default_fingerprint(Some("fakeprov2/dup-model"), Some("low"));
        store.update_record(&id, vec![("appliedBotDefault", Some(legacy.into())), ("modelSource", Some("session".into()))]).await.unwrap();
        r.say(&id, "legacy").await;
        assert_eq!(r.chosen(&id).await, chosen("session", "fakeprov/dup-model", "medium"));
        // After reading the legacy record, future changes have independent ownership.
        r.write_config(config("fakeprov2/dup-model", "high"));
        r.say(&id, "change just thinking").await;
        assert_eq!(r.chosen(&id).await, chosen("session", "fakeprov/dup-model", "high"));
    });
}

#[test]
fn returns_to_pis_own_default_when_the_bot_default_is_cleared_but_leaves_a_conversations_choice_alone() {
    run(async {
        let setup = Setup::default().config(config("fakeprov2/dup-model", "")).native_default(Some(("fakeprov", "plain-model", "off")));
        let r = setup.rig().await;
        let (first, second) = (r.session().await, r.session().await);
        r.say(&first, "a").await;
        r.say(&second, "b").await;
        set_model(&r, &second, "fakeprov", "dup-model").await;
        r.write_config(config("", ""));
        r.say(&first, "a2").await;
        r.say(&second, "b2").await;
        assert_eq!(r.chosen(&first).await, chosen("native", "fakeprov/plain-model", "off"));
        let (source, model, _) = r.chosen(&second).await;
        assert_eq!((source, model.as_str()), ("session", "fakeprov/dup-model"));
        assert_eq!(r.catalog_calls.get(), 1);
    });
}

#[test]
fn keeps_the_current_model_and_says_so_when_pis_default_is_unavailable() {
    run(async {
        let r = Setup::default().config(config("fakeprov2/dup-model", "")).native_default(None).rig().await;
        let id = r.session().await;
        r.say(&id, "a").await;
        let notices = r.notices(&id);
        r.write_config(config("", ""));
        r.say(&id, "b").await;
        assert_eq!(r.chosen(&id).await.1, "fakeprov2/dup-model");
        assert_eq!(notices.borrow().len(), 1);
        assert_eq!(notices.borrow()[0].0, "warning");
    });
}

#[test]
fn applies_a_ticket_override_on_every_turn_without_disturbing_the_bot_default_bookkeeping() {
    run(async {
        let r = Setup::default().rig().await;
        let id = r.session().await;
        let ticket = EngineOverride { model: Some("fakeprov2/dup-model".into()), effort: Some(Effort::High), antigravity_conversation: false };
        r.send(&id, &message("x").set(|input| input.engine_override = Some(ticket))).await.unwrap();
        assert_eq!(models(&r.pi()), ["fakeprov2/dup-model"]);
        assert_eq!(levels(&r.pi()).last().unwrap(), "high");
        assert_eq!(r.chosen(&id).await.0, "ticket");
        assert!(r.record(&id).get("appliedBotDefault").is_none());
    });
}

#[test]
fn rejects_an_unavailable_model_and_an_unsupported_thinking_level_instead_of_letting_pi_substitute() {
    run(async {
        let r = Setup::default().config(config("anthropic/not-signed-in", "")).rig().await;
        let id = r.session().await;
        contains(r.fails(&id, &message("x")).await.message(), "Invalid model selection: anthropic/not-signed-in is not available in Pi");
        assert!(r.pi().sent("prompt").is_empty());
        r.write_config(config("not-a-reference", ""));
        contains(r.fails(&id, &message("x")).await.message(), "not a Pi provider/model reference");
        r.write_config(config("fakeprov/plain-model", "high"));
        contains(r.fails(&id, &message("x")).await.message(), "fakeprov/plain-model has no \"high\" effort (available: off)");
        // Pi would have clamped silently and answered success.
        assert!(levels(&r.pi()).is_empty());
        assert!(r.native().set_thinking_level(&id, Some("max")).await.unwrap_err().is(PI_NATIVE_REJECTED));
    });
}

#[test]
fn does_not_resend_a_model_the_session_already_runs() {
    run(async {
        let r = Setup::default().config(config("fakeprov/dup-model", "")).rig().await;
        let id = r.session().await;
        r.say(&id, "x").await;
        // Every set_model appends a model_change entry to the transcript.
        assert!(models(&r.pi()).is_empty());
        assert_eq!(r.record(&id)["appliedBotDefault"], pi_bot_default_fingerprint(Some("fakeprov/dup-model"), None));
    });
}

#[test]
fn explains_a_missing_sign_in_in_host_terms() {
    run(async {
        let r = Setup::pi(script().models([])).rig().await;
        let id = r.session().await;
        let error = r.fails(&id, &message("hi")).await;
        contains(error.message(), "Pi has no usable model");
        lacks(error.message(), "synthetic");
        lacks(error.message(), "/login ");
        assert!(r.native().get_state(&id).await.unwrap().model.is_none());
    });
}
