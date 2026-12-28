//! `tests/speed-modes.test.ts`: the OMP adapter's own part.
mod common;

use common::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use tb_engine_api::SettingsCancellation;
use tb_engine_api::*;
use tb_engine_kit::Env;
use tb_engine_omp::omp_rpc_adapter::{OmpRpcAdapter, OmpRpcAdapterOptions};
use tb_engine_omp::omp_session_store::OmpSessionStore;
use tb_js::json::ValueExt;
use tb_js::{AbortController, Deferred, JsError, Promise, Value, json, obj};

fn store(dir: &TempDir) -> OmpSessionStore {
    OmpSessionStore::new(&dir.text(), Env::new(), None)
}

async fn saved_tier(store: &OmpSessionStore, key: &str) -> Option<String> {
    store.get_record(key).await.unwrap().unwrap().service_tier().map(str::to_owned)
}

#[test]
fn does_not_save_a_cancelled_cold_session_tier_queued_behind_another_write() {
    run(async {
        let dir = TempDir::new();
        let sessions = store(&dir);
        let keys = ["session_a".to_owned(), "conversation_a".to_owned()];
        sessions.set_service_tier(&keys, Some("priority"), None).await.unwrap();
        // The cancelled write waits behind another one and is cancelled while
        // that one replaces the file.
        let cancel = AbortController::new();
        let late = cancel.clone();
        let first = SettingsCancellation {
            on_commit_start: Some(Rc::new(move || {
                late.abort_with(JsError::new("gateway_call_timeout"));
                Box::new(|| {})
            })),
            ..Default::default()
        };
        let set = |keys: Vec<String>, tier: &'static str, cancel| {
            let sessions = sessions.clone();
            Promise::start(async move { sessions.set_service_tier(&keys, Some(tier), Some(cancel)).await })
        };
        let first = set(vec!["session_b".into()], "priority", first);
        let pending = set(keys.to_vec(), "flex", SettingsCancellation { signal: Some(cancel.signal()), ..Default::default() });
        fails_with(pending.await, "gateway_call_timeout");
        first.await.unwrap();
        assert_eq!(saved_tier(&sessions, "session_b").await.as_deref(), Some("priority"));
        for key in &keys {
            assert_eq!(saved_tier(&sessions, key).await.as_deref(), Some("priority"));
            assert_eq!(saved_tier(&store(&dir), key).await.as_deref(), Some("priority"));
        }
    });
}

/// What the scripted OMP does differently in one part of the test.
#[derive(Default)]
struct Behaviour {
    hold_state: RefCell<Option<Deferred<Rc<dyn Fn()>>>>,
    streaming: Cell<bool>,
    suppress_fast_activation: Cell<bool>,
    suppress_ultrafast_command: Cell<bool>,
}

struct Native {
    behaviour: Rc<Behaviour>,
    fast: Cell<bool>,
    fast_tier: Cell<Option<&'static str>>,
    slow: Cell<bool>,
    /// provider, id, service tiers
    model: RefCell<(String, String, Option<Vec<&'static str>>)>,
    session_file: RefCell<String>,
}

impl Native {
    fn fast_supported(&self) -> Option<bool> {
        match &*self.model.borrow().0 {
            "anthropic" => Some(true),
            "proxy" => Some(false),
            _ => None,
        }
    }
    fn offers(&self, tier: &str) -> bool {
        self.fast_supported().unwrap_or_else(|| self.model.borrow().2.as_ref().is_some_and(|tiers| tiers.contains(&tier)))
    }
    fn fast_active(&self) -> bool {
        let forced = self.model.borrow().1 == "forced-fast";
        forced || (!self.behaviour.suppress_fast_activation.get() && self.fast.get() && self.fast_tier.get().is_some_and(|tier| self.offers(tier)))
    }
    fn set_fast(&self, tier: Option<&'static str>) {
        self.fast.set(tier.is_some());
        self.fast_tier.set(tier);
    }
    fn model(&self) -> Value {
        let (provider, id, tiers) = &*self.model.borrow();
        let cost = if provider == "deepseek" { json!({}) } else { json!({ "flex": 0.5, "priority": 2, "ultrafast": 6 }) };
        obj! {
            "provider": provider, "id": id, "name": id, "reasoning": true, "input": ["text"], "contextWindow": 200000,
            "maxTokens": 16384, "serviceTiers" ?: tiers.as_ref(), "serviceTierCost": cost,
        }
    }
    fn state(&self) -> Value {
        obj! {
            "sessionId": "omp_s1", "sessionFile": *self.session_file.borrow(), "model": self.model(), "thinkingLevel": "high",
            "isStreaming": self.behaviour.streaming.get(), "isCompacting": false, "isSettled": !self.behaviour.streaming.get(), "hasPendingAsyncWork": false,
            "steeringMode": "one-at-a-time", "followUpMode": "one-at-a-time", "interruptMode": "immediate",
            "autoCompactionEnabled": true, "messageCount": 0, "pendingMessageCount": 0,
            "fastModeSupported" ?: self.fast_supported(), "fastModeEnabled": self.fast.get(), "fastModeActive": self.fast_active(),
            "slowModeSupported": self.model.borrow().0 != "deepseek", "slowModeEnabled": self.slow.get(), "slowModeScope": "session",
        }
    }
    fn answer(self: &Rc<Self>, cmd: &Value, omp: &FakeOmp) {
        match kind(cmd) {
            "get_state" => {
                let hold = self.behaviour.hold_state.take();
                let (native, cmd, omp) = (self.clone(), cmd.clone(), omp.clone());
                let respond = move || omp.reply(&cmd, native.state());
                match hold {
                    Some(hold) => drop(hold.resolve(Rc::new(respond))),
                    None => respond(),
                }
            }
            "open_session" | "switch_session" => {
                if let Some(dir) = cmd.str_prop("sessionDir") {
                    *self.session_file.borrow_mut() = format!("{dir}/session.jsonl");
                }
                if let Some(file) = cmd.str_prop("sessionPath") {
                    *self.session_file.borrow_mut() = file.into();
                }
                omp.reply(
                    cmd,
                    json!({ "cancelled": false, "resumed": kind(cmd) == "switch_session", "sessionId": "omp_s1", "sessionFile": *self.session_file.borrow() }),
                );
            }
            "get_available_commands" => omp.reply(
                cmd,
                json!({ "commands": [
                    { "name": "fast", "source": "builtin", "description": "Toggle fast" },
                    { "name": "ultrafast", "source": "builtin", "description": "Toggle ultrafast" },
                    { "name": "slow", "source": "builtin", "description": "Toggle slow" },
                ] }),
            ),
            "set_model" => {
                let (provider, id) = (text(cmd, "provider"), text(cmd, "modelId"));
                let tiers = match provider {
                    "deepseek" => Some(vec![]),
                    "anthropic" => None,
                    _ if id == "gpt-6.2-sol" => Some(vec!["priority", "ultrafast"]),
                    _ => Some(vec!["priority"]),
                };
                *self.model.borrow_mut() = (provider.into(), id.into(), tiers);
                if matches!(provider, "anthropic" | "proxy") {
                    self.set_fast(None);
                }
                omp.reply(cmd, self.model());
            }
            "set_fast_mode" => {
                let enabled = cmd["enabled"] == true;
                if enabled && !self.offers("priority") {
                    return omp.fail(cmd, "Fast mode is unavailable for the current model.", None);
                }
                self.set_fast(enabled.then_some("priority"));
                if enabled {
                    self.slow.set(false);
                }
                omp.reply(cmd, json!({ "enabled": enabled, "active": enabled }));
            }
            "set_slow_mode" => {
                let enabled = cmd["enabled"] == true;
                if enabled && self.model.borrow().0 == "deepseek" {
                    return omp.fail(cmd, "Slow mode is unavailable for the current model.", None);
                }
                self.slow.set(enabled);
                if enabled {
                    self.set_fast(None);
                }
                omp.reply(cmd, json!({ "enabled": enabled }));
            }
            "prompt" => {
                let output = |text: &str| omp.send(json!({ "type": "command_output", "text": text }));
                match text(cmd, "message") {
                    "/ultrafast on" => {
                        if !self.behaviour.suppress_ultrafast_command.get() {
                            self.set_fast(Some("ultrafast"));
                            self.slow.set(false);
                            output("Ultrafast mode enabled.");
                        }
                    }
                    "/fast" => {
                        self.set_fast((!self.fast.get()).then_some("priority"));
                        self.slow.set(false);
                        output(if self.fast.get() { "Fast mode enabled." } else { "Fast mode disabled." });
                    }
                    _ => {
                        omp.reply(cmd, json!({ "agentInvoked": true }));
                        omp.answer("omp reply");
                        return omp.finish(cmd, true);
                    }
                }
                omp.reply(cmd, json!({ "agentInvoked": false }));
                omp.finish(cmd, false);
            }
            _ => answer_default(cmd, omp),
        }
    }
}

fn adapter(dir: &TempDir, behaviour: &Rc<Behaviour>) -> (OmpRpcAdapter, Spawned) {
    let own: Rc<RefCell<Option<Spawned>>> = Rc::default();
    let (seen, behaviour, root) = (own.clone(), behaviour.clone(), dir.text());
    let (spawn, kill, spawned) = spawner(move |index| {
        let args = seen.borrow().as_ref().unwrap().args.borrow()[index].clone();
        let tier = args.iter().find_map(|arg| arg.strip_prefix("--service-tier="));
        let native = Rc::new(Native {
            behaviour: behaviour.clone(),
            fast: Cell::new(matches!(tier, Some("priority" | "ultrafast"))),
            fast_tier: Cell::new(match tier {
                Some("ultrafast") => Some("ultrafast"),
                Some("priority") => Some("priority"),
                _ => None,
            }),
            slow: Cell::new(tier == Some("flex")),
            model: RefCell::new(("openai-codex".into(), "gpt-6.2-sol".into(), Some(vec!["priority", "ultrafast"]))),
            session_file: RefCell::new(format!("{root}/omp/sessions/fake-{index}.jsonl")),
        });
        let fake = FakeOmp::new(move |cmd, omp| native.answer(cmd, omp));
        fake.ready();
        fake
    });
    *own.borrow_mut() = Some(spawned.clone());
    let adapter = OmpRpcAdapter::new(OmpRpcAdapterOptions {
        config_path: Some(dir.path("config.json")),
        bridge_extension_path: Some(None),
        spawn_fn: Some(spawn),
        kill_process_tree_fn: Some(kill),
        ..options(dir)
    });
    (adapter, spawned)
}

fn speed(tier: SpeedTier, conversation: Option<&str>) -> SetSpeed {
    SetSpeed { conversation_key: conversation.map(str::to_owned), tier, cancel: None, expected_model: None }
}

type Shown = (Option<SpeedTier>, Option<SpeedTier>, Option<&'static str>);

fn shown(state: &ObservedSpeed) -> Shown {
    (state.configured, state.effective, state.effective_status)
}

#[test]
fn applies_speed_tiers_before_and_during_a_session_and_keeps_conversations_apart() {
    run(async {
        use SpeedTier::*;
        let dir = TempDir::new();
        let bypass = |more: Value| dir.config(with(json!({ "engine": "omp", "approvalMode": "bypass" }), more));
        let config_path = bypass(json!({}));
        let behaviour = Rc::new(Behaviour::default());
        let (engine, spawned) = adapter(&dir, &behaviour);
        let (conv_a, conv_b) = (Some("lark:gw_convA"), Some("lark:gw_convB"));
        let turn = async |engine: &OmpRpcAdapter, session: &str, input: UserMessageInput, conversation: Option<&str>| {
            let input = UserMessageInput { conversation_key: conversation.map(str::to_owned), ..input };
            engine.send_user_message(session, input).await.unwrap().text
        };
        let state =
            async |engine: &OmpRpcAdapter, session: Option<&str>, conversation: Option<&str>| engine.get_speed_state(session, conversation).await.unwrap();

        // 1. Before the first message conversation A picks priority; B stays untouched.
        let before = engine.set_speed_state(None, speed(Priority, conv_a)).await.unwrap().unwrap();
        assert_eq!((before.live, before.configured), (false, Some(Priority)));
        assert_eq!(state(&engine, None, conv_b).await, None);
        turn(&engine, "sessA", message("hello A"), conv_a).await;
        turn(&engine, "sessB", message("hello B"), conv_b).await;
        assert!(spawned.args.borrow()[0].contains(&"--service-tier=priority".into()));
        assert!(!spawned.args.borrow()[1].iter().any(|arg| arg.starts_with("--service-tier=")));
        let a = state(&engine, Some("sessA"), conv_a).await.unwrap();
        assert_eq!((a.live, shown(&a)), (true, (Some(Priority), Some(Priority), Some("active"))));
        let b = state(&engine, Some("sessB"), conv_b).await.unwrap();
        assert_eq!((b.live, b.effective, b.effective_status), (true, Some(Default), Some("off")));

        // A stale model or a cancelled check must never send a speed change.
        let log_before = spawned.get(0).received().len();
        let stale = SetSpeed { expected_model: Some("openai-codex/gpt-6.2-astra".into()), ..speed(Flex, conv_a) };
        assert_eq!(engine.set_speed_state(Some("sessA"), stale).await.unwrap().unwrap_err().error, "speed_conflict");
        let captured = Deferred::<Rc<dyn Fn()>>::new();
        *behaviour.hold_state.borrow_mut() = Some(captured.clone());
        let (stop, committed) = (AbortController::new(), Rc::new(Cell::new(false)));
        let commit = committed.clone();
        let cancel = SettingsCancellation {
            signal: Some(stop.signal()),
            deadline_at: None,
            on_commit_start: Some(Rc::new(move || {
                commit.set(true);
                Box::new(|| {})
            })),
        };
        let late = {
            let (engine, input) = (engine.clone(), SetSpeed { cancel: Some(cancel), ..speed(Flex, conv_a) });
            Promise::start(async move { engine.set_speed_state(Some("sessA"), input).await })
        };
        let reply_to_state = captured.promise().await.unwrap();
        stop.abort_with(JsError::new("gateway_call_timeout"));
        reply_to_state();
        fails_with(late.await, "gateway_call_timeout");
        assert!(!committed.get());
        assert_eq!(spawned.get(0).received_types()[log_before..], ["get_state", "get_state"]);
        let config = tb_js::json::parse(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
        assert!(config.prop("ompServiceTier").is_none());

        // Native speed RPCs can run while a prompt is streaming. A second prompt
        // could take over that turn's command output, so it must still wait.
        behaviour.streaming.set(true);
        let start = spawned.get(0).received().len();
        for tier in [Default, Flex, Priority] {
            let changed = engine.set_speed_state(Some("sessA"), speed(tier, conv_a)).await.unwrap().unwrap();
            assert_eq!((changed.effective, changed.busy), (Some(tier), Some(true)));
        }
        let busy = engine.set_speed_state(Some("sessA"), speed(Ultrafast, conv_a)).await.unwrap().unwrap_err();
        assert_eq!(busy.error, "speed_session_busy");
        assert!(!spawned.get(0).received_types()[start..].iter().any(|kind| kind == "prompt"));
        assert_eq!(state(&engine, Some("sessB"), conv_b).await.unwrap().effective, Some(Default));
        behaviour.streaming.set(false);

        // A local no-op looks like a successful Ultrafast switch in the state.
        behaviour.suppress_ultrafast_command.set(true);
        let refused = engine.set_speed_state(Some("sessA"), speed(Ultrafast, conv_a)).await.unwrap().unwrap_err();
        assert_eq!(refused.error, "speed_apply_failed");
        assert_eq!(saved_tier(&store(&dir), "sessA").await.as_deref(), Some("priority"));
        behaviour.suppress_ultrafast_command.set(false);

        // 2. Live: priority -> ultrafast -> flex -> off.
        for (tier, status) in [(Ultrafast, "active"), (Flex, "active"), (Default, "off")] {
            let set = engine.set_speed_state(Some("sessA"), speed(tier, conv_a)).await.unwrap().unwrap();
            assert_eq!(shown(&set), (Some(tier), Some(tier), Some(status)));
        }

        // 3. The native /fast command still works and is followed.
        assert!(turn(&engine, "sessA", typed("/fast"), conv_a).await.contains("Fast mode enabled."));
        let a = state(&engine, Some("sessA"), conv_a).await.unwrap();
        assert_eq!((a.live, shown(&a)), (true, (Some(Priority), Some(Priority), Some("active"))));

        // 4. A model without speeds falls back and refuses Fast.
        bypass(json!({ "model": "deepseek/deepseek-v4-pro" }));
        turn(&engine, "sessA", message("after switch"), conv_a).await;
        let a = state(&engine, Some("sessA"), conv_a).await.unwrap();
        assert_eq!(
            (a.model.as_deref(), a.effective, a.effective_status, a.reason_code.as_deref()),
            (Some("deepseek/deepseek-v4-pro"), Some(Default), Some("fallback"), Some("model_unsupported"))
        );
        let refused = engine.set_speed_state(Some("sessA"), speed(Priority, conv_a)).await.unwrap().unwrap_err();
        assert_eq!(refused.error, "speed_model_unsupported");
        engine.destroy().await.unwrap();

        // 5. A new process of the same session starts with the saved speed.
        bypass(json!({}));
        let (resumed, spawned) = adapter(&dir, &behaviour);
        turn(&resumed, "sessA", message("resumed turn"), conv_a).await;
        assert!(spawned.args.borrow()[0].contains(&"--service-tier=priority".into()));

        // A saved Fast is restored on the selected Anthropic model, whose
        // capability appears only in get_state, after the first model is replaced.
        let anthropic = "anthropic/claude-opus-example";
        bypass(json!({ "model": anthropic, "ompServiceTier": "priority" }));
        turn(&resumed, "sessC", message("Anthropic"), None).await;
        let native = spawned.last();
        let writes: Vec<String> = native.received_types().into_iter().filter(|kind| matches!(&**kind, "set_model" | "set_fast_mode" | "prompt")).collect();
        assert_eq!(writes, ["set_model", "set_fast_mode", "prompt"]);
        let c = state(&resumed, Some("sessC"), None).await.unwrap();
        assert_eq!((c.model.as_deref(), c.fast_mode_supported, c.effective, c.effective_status), (Some(anthropic), Some(true), Some(Priority), Some("active")));
        let expecting = |tier| SetSpeed { expected_model: Some(anthropic.into()), ..speed(tier, None) };
        let off = resumed.set_speed_state(Some("sessC"), expecting(Default)).await.unwrap().unwrap();
        assert_eq!(shown(&off), (Some(Default), Some(Default), Some("off")));

        behaviour.suppress_fast_activation.set(true);
        let refused = resumed.set_speed_state(Some("sessC"), expecting(Priority)).await.unwrap().unwrap_err();
        assert_eq!(refused.error, "speed_apply_failed");
        assert_eq!(saved_tier(&store(&dir), "sessC").await.as_deref(), Some("default"));
        behaviour.suppress_fast_activation.set(false);

        bypass(json!({ "model": "proxy/forced-fast" }));
        turn(&resumed, "sessC", message("Native fixed Fast"), None).await;
        let c = state(&resumed, Some("sessC"), None).await.unwrap();
        assert_eq!(
            (c.model.as_deref(), c.fast_mode_supported, c.fast_mode_enabled, c.fast_mode_active),
            (Some("proxy/forced-fast"), Some(false), Some(false), Some(true))
        );
        assert_eq!((c.effective, c.effective_status), (Some(Priority), Some("active")));
        let preflight = native.received().len();
        assert_eq!(resumed.set_speed_state(Some("sessC"), speed(Priority, None)).await.unwrap().unwrap_err().error, "speed_model_unsupported");
        assert_eq!(resumed.set_speed_state(Some("sessC"), speed(Default, None)).await.unwrap().unwrap_err().error, "speed_apply_failed");
        assert_eq!(native.received_types()[preflight..], ["get_state", "get_state", "get_state"]);
        resumed.destroy().await.unwrap();
    });
}
