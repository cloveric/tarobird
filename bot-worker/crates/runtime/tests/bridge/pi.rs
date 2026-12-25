//! "Pi live session snapshots and mutation boundaries" of
//! `tests/pi-session-controls.test.ts`.
use std::cell::Cell;
use std::rc::Rc;

use async_trait::async_trait;
use tb_core_api::{ControlScope, ConversationScope, CoreBridge};
use tb_engine_api::*;
use tb_js::{Deferred, JsError, Res, Value, json};
use tb_protocol::pi_session::pi_session_snapshot_schema;
use tb_runtime::EngineBridge;

use crate::support::*;

struct Live {
    current: Cell<bool>,
    state: Script<(), Reply<Value>>,
    models: Script<(), Reply<Vec<Value>>>,
    commands: Script<(), Reply<Vec<Value>>>,
    model: Script<(Option<(String, String)>, IsCurrentSession), Reply<Value>>,
    thinking: Script<(Option<String>, IsCurrentSession), Reply<Value>>,
}

#[async_trait(?Send)]
impl PiLiveSession for Live {
    fn token(&self) -> &str {
        "opaque_worker_generation"
    }
    fn is_current(&self) -> bool {
        self.current.get()
    }
    async fn get_state(&self) -> Res<Value> {
        self.state.call(()).await
    }
    async fn list_models(&self) -> Res<Vec<Value>> {
        self.models.call(()).await
    }
    async fn list_commands(&self) -> Res<Vec<Value>> {
        self.commands.call(()).await
    }
    async fn set_model(&self, model: Option<(String, String)>, is_current: IsCurrentSession) -> Res<Value> {
        self.model.call((model, is_current)).await
    }
    async fn set_thinking_level(&self, level: Option<&str>, is_current: IsCurrentSession) -> Res<Value> {
        self.thinking.call((level.map(str::to_owned), is_current)).await
    }
}

fn not_found(message: &str) -> JsError {
    errors::pi_native_rejected(message, "not-found", None)
}

struct Fixture {
    scope: ConversationScope,
    stored: Rc<Stored>,
    adapter: Rc<Adapter>,
    live: Rc<Live>,
    bridge: EngineBridge,
    state: Value,
}

async fn fixture() -> Fixture {
    let native = unique("native");
    let state = json!({
        "sessionId": native,
        "model": { "provider": "provider", "modelId": "model", "name": "Model", "reasoning": true, "input": ["text"], "contextWindow": 1000 },
        "modelSource": "session",
        "thinkingLevel": "high",
        "availableThinkingLevels": ["off", "high"],
        "isStreaming": true,
        "isCompacting": false,
        "steeringMode": "all",
        "followUpMode": "all",
        "autoCompactionEnabled": true,
        "pending": { "steering": [], "followUp": [] },
        "bridge": "connected",
        "ui": { "status": { "progress": "Running" }, "widgets": { "steps": { "lines": ["Step 1"], "placement": "aboveEditor" } }, "title": "Session" },
    });
    let (read, model, thinking) = (state.clone(), state.clone(), state.clone());
    let guarded = |check: IsCurrentSession, state: Value| reply(async move { if check().await? { Ok(state) } else { Err(not_found("stale")) } });
    let live = Rc::new(Live {
        current: Cell::new(true),
        state: Script::new(move |()| ok(read.clone())),
        models: Script::new(|()| {
            ok(vec![
                json!({ "provider": "provider", "id": "model", "name": "Model", "reasoning": true, "apiKey": "MUST_NOT_LEAVE_HOST", "baseUrl": "https://private.invalid" }),
            ])
        }),
        commands: Script::new(|()| {
            ok(vec![json!({ "name": "lab:2", "source": "extension", "description": "Native command", "filePath": "PRIVATE_SOURCE", "scope": "project" })])
        }),
        model: Script::new(move |(_, check)| guarded(check, model.clone())),
        thinking: Script::new(move |(_, check)| guarded(check, thinking.clone())),
    });
    let (stored, adapter) = (Stored::new(), Adapter::new(|session_id, _| ok(answer_from("done", &session_id))));
    let running = live.clone();
    adapter.pi.always(move |_| running.current.get().then(|| running.clone() as Rc<dyn PiLiveSession>));
    let scope = ConversationScope::new(84, unique("lark:chat"));
    stored.select(&scope, &native).await;
    Fixture { bridge: bridge(stored.clone(), &adapter), scope, stored, adapter, live, state }
}

impl Fixture {
    fn control(&self) -> ControlScope {
        ControlScope { chat_id: 84, conversation_key: self.scope.conversation_key.clone().unwrap(), is_current_session: None }
    }
    async fn read(&self) -> Value {
        self.bridge.get_pi_session(self.control()).await.unwrap()
    }
    async fn token(&self) -> String {
        self.read().await["session"]["token"].as_str().unwrap().to_owned()
    }
    async fn change_in(&self, control: ControlScope, token: &str, action: &str, value: Value) -> Value {
        self.bridge.change_pi_session(control, json!({ "expectedSession": token, "action": action, "value": value })).await.unwrap()
    }
    async fn change(&self, action: &str, value: Value) -> Value {
        let token = self.token().await;
        self.change_in(self.control(), &token, action, value).await
    }
    fn untouched(&self) {
        assert_eq!((self.live.model.count(), self.live.thinking.count()), (0, 0));
    }
}

fn nothing() -> Value {
    json!({ "supported": true })
}
fn stale() -> Value {
    json!({ "outcome": "rejected", "reason": "stale" })
}
fn uncertain() -> Value {
    json!({ "outcome": "unknown", "reason": "uncertain" })
}
fn invalid(detail: Value) -> Value {
    json!({ "outcome": "rejected", "reason": "invalid", "detail": detail })
}

#[test]
fn shows_a_running_worker_without_its_private_data() {
    local(async {
        let f = fixture().await;
        let read = f.read().await;
        let session = &read["session"];
        assert_eq!(
            (&session["model"], &session["thinking"], &session["busy"], &session["ui"]),
            (&json!("provider/model"), &json!("high"), &json!(true), &f.state["ui"])
        );
        assert_eq!(session["commands"], json!([{ "name": "lab:2", "source": "extension", "description": "Native command" }]));
        assert_ne!(session["token"], f.state["sessionId"]);
        for private in ["PRIVATE_SOURCE", "MUST_NOT_LEAVE_HOST", "private.invalid"] {
            assert!(!read.to_string().contains(private));
        }
        assert_eq!(pi_session_snapshot_schema().ok(&read).as_ref(), Some(&read));
        assert_eq!(f.adapter.send.count(), 0);
        // The commands are an extra; without them the rest is still shown.
        f.live.commands.always(|()| fail("no commands"));
        assert_eq!(f.read().await["session"]["commands"], json!([]));
        f.live.models.always(|()| fail("no models"));
        assert_eq!(f.read().await, nothing());
    });
}

#[test]
fn a_missing_or_retired_worker_is_not_started() {
    local(async {
        let f = fixture().await;
        f.live.current.set(false);
        assert_eq!(f.read().await, nothing());
        f.stored.command(&f.scope, None).await.await.unwrap();
        assert_eq!(f.read().await, nothing());
        let without = bridge(f.stored.clone(), &Adapter::answering("unused"));
        assert_eq!(without.get_pi_session(f.control()).await.unwrap(), json!({ "supported": false }));
        assert_eq!(without.change_pi_session(f.control(), json!({})).await.unwrap(), json!({ "outcome": "rejected", "reason": "unsupported" }));
        assert_eq!((f.live.state.count(), f.adapter.send.count()), (0, 0));
        assert!(f.stored.bound.borrow().is_empty());
    });
}

#[test]
fn a_snapshot_of_a_session_that_was_left_is_discarded() {
    local(async {
        for reader in ["models", "commands"] {
            let f = Rc::new(fixture().await);
            let other = f.clone();
            let leaving = move |()| {
                let f = other.clone();
                reply(async move {
                    f.stored.select(&f.scope, &unique("next")).await;
                    Ok(Vec::new())
                })
            };
            if reader == "models" {
                f.live.models.always(leaving)
            } else {
                f.live.commands.always(leaving)
            }
            assert_eq!(f.read().await, nothing());
        }
    });
}

#[test]
fn the_session_belongs_to_the_conversation_whose_turn_runs() {
    local(async {
        let (f, finish) = (fixture().await, Deferred::new());
        let token = f.token().await;
        f.live.state.clear();
        let other = ConversationScope::new(84, unique("lark:other"));
        f.stored.select(&other, f.state["sessionId"].as_str().unwrap()).await;
        let held = finish.promise();
        f.adapter.send.once(move |_| reply(held.clone()));
        let turn = start(&f.bridge, message_in(&other, "work"));
        until(|| f.adapter.send.count() == 1).await;
        assert_eq!(f.read().await, nothing());
        assert_eq!(f.change_in(f.control(), &token, "model", json!("provider/model")).await, stale());
        assert_eq!(f.live.state.count(), 0);
        f.untouched();
        finish.resolve(answer("done"));
        turn.await.unwrap();
        assert_eq!(f.token().await, token);
    });
}

#[test]
fn changes_only_the_worker_that_was_shown() {
    local(async {
        let f = fixture().await;
        let token = f.token().await;
        assert_eq!(f.change("model", json!("provider/model")).await, json!({ "outcome": "accepted" }));
        assert_eq!(f.live.model.last().0, Some(("provider".to_owned(), "model".to_owned())));
        assert_eq!(f.change("thinking", Value::Null).await, json!({ "outcome": "accepted" }));
        assert_eq!(f.live.thinking.last().0, None);
        assert_eq!(f.change_in(f.control(), "stale", "model", Value::Null).await, stale());
        // The same native session, seen from another conversation.
        let borrowed = ConversationScope::new(84, unique("lark:borrowed"));
        f.stored.select(&borrowed, f.state["sessionId"].as_str().unwrap()).await;
        let control = ControlScope { conversation_key: borrowed.conversation_key.unwrap(), ..f.control() };
        assert_eq!(f.change_in(control, &token, "model", Value::Null).await, stale());
        assert_eq!((f.live.model.count(), f.live.thinking.count()), (1, 1));
    });
}

#[test]
fn a_history_change_during_the_callers_check_stops_the_control() {
    local(async {
        let (f, release) = (Rc::new(fixture().await), Deferred::new());
        let token = f.token().await;
        let (other, change) = (f.clone(), release.clone());
        let is_current_session: IsCurrentSession = Rc::new(move || {
            let (f, release) = (other.clone(), change.clone());
            reply(async move {
                change_history(&f.bridge, &f.adapter, &f.scope, &release).await;
                Ok(true)
            })
        });
        let control = ControlScope { is_current_session: Some(is_current_session), ..f.control() };
        assert_eq!(f.change_in(control, &token, "model", Value::Null).await, stale());
        f.untouched();
        release.resolve(());
    });
}

/// The engine may have written before it noticed, so nothing is claimed.
#[test]
fn a_worker_lost_during_the_write_leaves_an_uncertain_result() {
    local(async {
        let f = Rc::new(fixture().await);
        let other = f.clone();
        f.live.model.once(move |(_, check)| {
            let f = other.clone();
            reply(async move {
                f.stored.select(&f.scope, &unique("other")).await;
                if check().await? { Ok(f.state.clone()) } else { Err(not_found("stale")) }
            })
        });
        assert_eq!(f.change("model", Value::Null).await, uncertain());

        for (fails, value) in [(false, Value::Null), (true, json!("provider/model"))] {
            let f = fixture().await;
            let (live, state) = (f.live.clone(), f.state.clone());
            f.live.model.once(move |_| {
                live.current.set(false);
                if fails { fail(not_found("post-write worker guard")) } else { ok(state.clone()) }
            });
            assert_eq!(f.change("model", value).await, uncertain());
        }
        let f = fixture().await;
        f.live.model.once(|_| fail(JsError::class(&["PiNativeUncertainError"], "set_model")));
        assert_eq!(f.change("model", Value::Null).await, uncertain());
    });
}

#[test]
fn says_why_a_value_was_refused() {
    local(async {
        let f = fixture().await;
        let refuse = |reason, allowed: Option<&[&str]>| {
            errors::pi_native_rejected("refused", reason, allowed.map(|levels| levels.iter().map(|level| (*level).to_owned()).collect()))
        };
        f.live.model.always(move |_| fail(refuse("model-unavailable", None)));
        for (value, kind) in
            [(Value::Null, "default_unavailable"), (json!("provider/nonexistent-9"), "model_not_found"), (json!("google/gemini-3-pro"), "provider_unavailable")]
        {
            assert_eq!(f.change("model", value).await, invalid(json!({ "kind": kind })));
        }
        let token = f.token().await;
        f.live.models.always(|()| fail("no catalog"));
        assert_eq!(f.change_in(f.control(), &token, "model", json!("provider/model")).await, invalid(json!({ "kind": "model_unavailable" })));
        let f = fixture().await;
        f.live.thinking.once(move |_| fail(refuse("thinking-unsupported", None)));
        assert_eq!(f.change("thinking", Value::Null).await, invalid(json!({ "kind": "thinking_unsupported" })));
        f.live.thinking.once(move |_| fail(refuse("thinking-unsupported", Some(&["off", "high", "unknown-level"]))));
        assert_eq!(f.change("thinking", json!("minimal")).await, invalid(json!({ "kind": "thinking_unsupported", "allowed": ["off", "high"] })));
    });
}

#[test]
fn refuses_malformed_values_before_any_write() {
    local(async {
        let f = fixture().await;
        assert_eq!(f.change("model", json!("unqualified")).await, invalid(json!({ "kind": "model_invalid" })));
        let levels = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];
        assert_eq!(f.change("thinking", json!("unsupported")).await, invalid(json!({ "kind": "thinking_invalid", "allowed": levels })));
        f.untouched();
    });
}

/// Own case: what a Pi extension may put on the screen is cut to size.
#[test]
fn cleans_what_an_extension_shows() {
    local(async {
        let mut f = fixture().await;
        let long = format!("\u{1b}[31mred\u{1b}[0m\u{0007}{}", "x".repeat(2_000));
        let status: tb_js::Map<String, Value> = (0..30).map(|index| (format!("key-{index}"), json!("text"))).collect();
        f.state["ui"] = json!({ "status": status, "widgets": { "a": { "lines": vec![long.clone(); 25], "placement": "belowEditor" }, "b": { "lines": [], "placement": "elsewhere" }, "__proto__": { "lines": [], "placement": "aboveEditor" } }, "title": long });
        let state = f.state.clone();
        f.live.state.always(move |()| ok(state.clone()));
        let ui = f.read().await["session"]["ui"].clone();
        let shown = ui["title"].as_str().unwrap();
        assert!(shown.starts_with("redxxx") && shown.len() == 200, "{shown}");
        assert_eq!(ui["status"].as_object().unwrap().len(), 20);
        assert_eq!(ui["widgets"].as_object().unwrap().keys().collect::<Vec<_>>(), ["a"]);
        let lines = ui["widgets"]["a"]["lines"].as_array().unwrap();
        assert_eq!((lines.len(), lines[0].as_str().unwrap().len()), (20, 1000));
    });
}
