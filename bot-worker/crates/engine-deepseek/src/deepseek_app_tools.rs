//! `src/codex/deepseek-app-tools.ts`: the worker's end of the private pipe to
//! the App plugin inside the harness.
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use tb_engine_api::{AppPlatformTools, ToolCall, ToolCallResult};
use tb_engine_kit::child::Pipe;
use tb_engine_kit::native_app_pipe::NativeAppPipe;
use tb_js::json::ValueExt;
use tb_js::{AbortSignal, JsError, Promise, Res, Value, json, obj, z};

use crate::deepseek_title::{DeepSeekTitleReply, DeepSeekTitleRequest};

const REPLY_MS: u64 = 30_000;

/// The App's tools for one prompt.
#[derive(Clone)]
pub struct DeepSeekAppToolBinding {
    pub session_id: String,
    pub source_rpc_id: String,
    pub tools: AppPlatformTools,
    pub signal: AbortSignal,
    pub on_activity: Option<Rc<dyn Fn()>>,
}

macro_rules! outcomes {
    ($(#[$note:meta])* $name:ident, $schema:ident { $($variant:ident = $text:literal),+ $(,)? }) => {
        $(#[$note])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum $name { $($variant),+ }

        impl $name {
            pub(crate) fn of(reply: Option<&Value>) -> Res<Self> {
                let reply = $schema().parse_opt(reply)?;
                match reply.as_ref().and_then(|reply| reply.str_prop("outcome")) {
                    $(Some($text) => Ok(Self::$variant),)+
                    _ => Err(JsError::new("Invalid outcome")),
                }
            }
        }

        tb_js::schema! {
            fn $schema() = z::strict([("outcome", z::choice([$($text),+]))]);
        }
    };
}

outcomes! {
    /// What became of a prompt that was to be withdrawn.
    DeepSeekPromptStop, prompt_stop_schema {
        Removed = "removed", Cancelled = "cancelled", Settled = "settled", Missing = "missing",
        Unsupported = "unsupported", Merged = "merged",
    }
}

outcomes! {
    DeepSeekPromptSteer, prompt_steer_schema {
        Accepted = "accepted", Queued = "queued", Stale = "stale", NotReady = "not_ready", Unsupported = "unsupported",
    }
}

/// Whose turn takes the input. The plugin refuses it when another one runs.
#[derive(Clone, Debug)]
pub enum DeepSeekSteerTarget {
    /// By the RPC id of the prompt.
    Prompt(String),
    /// By the id of the goal.
    Goal(String),
}

#[derive(Clone, Debug)]
pub struct DeepSeekSteerInput {
    pub session_id: String,
    pub target: DeepSeekSteerTarget,
    pub expected_turn: i64,
    pub request_id: String,
    pub text: String,
    pub client_time_zone: String,
}

impl DeepSeekSteerInput {
    pub(crate) fn to_value(&self) -> Value {
        let (prompt, goal) = match &self.target {
            DeepSeekSteerTarget::Prompt(id) => (Some(id), None),
            DeepSeekSteerTarget::Goal(id) => (None, Some(id)),
        };
        obj! {
            "sessionId": &self.session_id,
            "sourceRpcId" ?: prompt,
            "goalId" ?: goal,
            "expectedTurn": self.expected_turn,
            "requestId": &self.request_id,
            "text": &self.text,
            "clientTimeZone": &self.client_time_zone,
        }
    }
}

/// A goal and the state of it that was seen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GoalRef {
    pub id: String,
    pub revision: i64,
}

impl GoalRef {
    pub fn to_value(&self) -> Value {
        json!({ "id": self.id, "revision": self.revision })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeepSeekBudgetPause {
    Paused(GoalRef),
    Stale,
    Unsupported,
}

impl DeepSeekBudgetPause {
    pub(crate) fn of(reply: Option<&Value>) -> Res<Self> {
        let reply = budget_pause_schema().parse_opt(reply)?.unwrap_or_default();
        Ok(match (reply.str_prop("outcome"), reply.prop("ref")) {
            (Some("paused"), Some(goal)) => {
                Self::Paused(GoalRef { id: goal.str_prop("id").unwrap_or_default().to_owned(), revision: goal.i64_prop("revision").unwrap_or_default() })
            }
            (Some("stale"), _) => Self::Stale,
            _ => Self::Unsupported,
        })
    }
}

tb_js::schema! {
    fn budget_pause_schema() = z::tagged("outcome", [
        z::strict([("outcome", z::literal("paused")), ("ref", z::strict([("id", z::string().min(1)), ("revision", z::number().int().positive())]))]),
        z::strict([("outcome", z::choice(["stale", "unsupported"]))]),
    ]);

    fn call_schema() = z::strict([
        ("sessionId", z::string().min(1)), ("sourceRpcId", z::string().uuid()), ("callId", z::string().min(1).max(256)),
        ("rootCallId", z::string().min(1).max(256)), ("name", z::string()), ("arguments", z::unknown()),
    ]);
}

struct Execution {
    key: String,
    result: Promise<Option<Value>>,
}

struct Binding {
    input: DeepSeekAppToolBinding,
    executions: RefCell<HashMap<String, Execution>>,
}

type Bindings = Rc<RefCell<HashMap<String, Rc<Binding>>>>;

pub struct DeepSeekAppTools {
    bindings: Bindings,
    pipe: NativeAppPipe,
}

fn denied() -> Promise<Option<Value>> {
    Promise::resolved(Some(json!({
        "text": "No matching active App turn; nothing was sent. Follow this turn's channel instructions and never claim delivery without a receipt.",
        "isError": true,
    })))
}

fn reply(result: ToolCallResult) -> Value {
    obj! { "text": result.text, "isError" ?: result.is_error.then_some(true) }
}

fn handle_call(bindings: &Bindings, method: &str, payload: Option<&Value>, signal: AbortSignal) -> Promise<Option<Value>> {
    if method != "call" {
        return denied();
    }
    let Ok(Some(call)) = call_schema().safe_parse(payload) else { return denied() };
    let text = |key: &str| call.str_prop(key).unwrap_or_default().to_owned();
    let (name, call_id, arguments) = (text("name"), text("callId"), call.prop("arguments").cloned().unwrap_or_default());
    let binding = bindings.borrow().get(&text("sourceRpcId")).cloned();
    let Some(binding) = binding.filter(|binding| {
        !binding.input.signal.is_aborted()
            && binding.input.session_id == text("sessionId")
            && binding.input.tools.definitions.iter().any(|tool| tool.name == name)
    }) else {
        return denied();
    };
    let key = json::stringify(&json!([name, arguments, text("rootCallId")]));
    if let Some(existing) = binding.executions.borrow().get(&call_id) {
        return if existing.key == key { existing.result.clone() } else { denied() };
    }
    // Known before the tool runs, so a repeated call finds it.
    let done = tb_js::Deferred::new();
    binding.executions.borrow_mut().insert(call_id.clone(), Execution { key, result: done.promise() });
    let input = binding.input.clone();
    let result = done.promise();
    tb_js::spawn(async move {
        let work = async {
            let abort_signal = AbortSignal::any([signal, input.signal]);
            abort_signal.throw_if_aborted()?;
            let on_activity: Rc<dyn Fn()> = {
                let (signal, on_activity) = (abort_signal.clone(), input.on_activity);
                Rc::new(move || {
                    if let Some(on_activity) = on_activity.as_ref().filter(|_| !signal.is_aborted()) {
                        on_activity();
                    }
                })
            };
            let call = ToolCall { name, arguments, call_id, session_id: input.session_id, abort_signal, on_activity: Some(on_activity) };
            (input.tools.call)(call).await
        };
        done.settle(work.await.map(|result| Some(reply(result))));
    });
    result
}

impl DeepSeekAppTools {
    pub fn new(input: Pipe, output: Pipe) -> Self {
        let bindings = Bindings::default();
        let known = bindings.clone();
        let pipe = NativeAppPipe::new(input, output, Rc::new(move |method, payload, signal| handle_call(&known, &method, payload.as_ref(), signal)), None);
        Self { bindings, pipe }
    }

    pub async fn is_idle(&self) -> Res<bool> {
        if !self.pipe.available() || !self.bindings.borrow().is_empty() {
            return Ok(false);
        }
        Ok(self.pipe.request("check-idle", Some(json!({})), None, Some(2_000)).await? == Some(Value::Bool(true)))
    }

    pub async fn install(&self, input: DeepSeekAppToolBinding) -> Res<bool> {
        if input.signal.is_aborted() {
            return Ok(false);
        }
        let definitions = serde_json::to_value(&*input.tools.definitions).unwrap_or_default();
        let request = json!({ "sessionId": input.session_id, "definitions": definitions });
        let result = self.pipe.request("install", Some(request), Some(&input.signal), Some(REPLY_MS)).await?;
        let installed = result.is_some_and(|result| result.bool_prop("installed") == Some(true));
        if input.signal.is_aborted() || !installed {
            return Ok(false);
        }
        let source = input.source_rpc_id.clone();
        if self.bindings.borrow().contains_key(&source) {
            return Err(JsError::new("App turn binding already exists"));
        }
        let signal = input.signal.clone();
        self.bindings.borrow_mut().insert(source.clone(), Rc::new(Binding { input, executions: RefCell::default() }));
        let bindings = Rc::downgrade(&self.bindings);
        let release = signal.on_abort(move |_| {
            let removed = bindings.upgrade().and_then(|bindings| bindings.borrow_mut().remove(&source));
            drop(removed);
        });
        release.forget();
        Ok(true)
    }

    pub async fn cancel_prompt(&self, session_id: &str, source_rpc_id: &str, keep_goal: bool) -> Res<DeepSeekPromptStop> {
        let request = json!({ "sessionId": session_id, "sourceRpcId": source_rpc_id, "keepGoal": keep_goal });
        DeepSeekPromptStop::of(self.pipe.request("cancel-prompt", Some(request), None, Some(REPLY_MS)).await?.as_ref())
    }

    pub async fn steer_prompt(&self, input: DeepSeekSteerInput) -> Res<DeepSeekPromptSteer> {
        if !self.pipe.available() {
            return Ok(DeepSeekPromptSteer::Unsupported);
        }
        DeepSeekPromptSteer::of(self.pipe.request("steer-prompt", Some(input.to_value()), None, Some(REPLY_MS)).await?.as_ref())
    }

    pub async fn pause_goal_for_budget(&self, session_id: &str, goal: &GoalRef) -> Res<DeepSeekBudgetPause> {
        if !self.pipe.available() {
            return Ok(DeepSeekBudgetPause::Unsupported);
        }
        let request = json!({ "sessionId": session_id, "ref": goal.to_value() });
        let answer = self.pipe.request("pause-goal-budget", Some(request), None, Some(REPLY_MS)).await?;
        DeepSeekBudgetPause::of(answer.as_ref())
    }

    pub async fn write_title(&self, input: DeepSeekTitleRequest, signal: &AbortSignal) -> Res<DeepSeekTitleReply> {
        if !self.pipe.available() {
            return Ok(DeepSeekTitleReply::Failed { usage: None });
        }
        DeepSeekTitleReply::of(self.pipe.request("write-title", Some(input.to_value()), Some(signal), None).await?.as_ref())
    }

    pub fn close(&self) {
        self.pipe.close();
        let bindings = std::mem::take(&mut *self.bindings.borrow_mut());
        drop(bindings);
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use tb_engine_api::ToolDefinition;
    use tb_engine_kit::native_app_pipe::PipeHandler;
    use tb_js::{AbortController, Map};

    use super::*;
    use crate::testing::run;

    type Calls = Rc<RefCell<Vec<(String, Value, String, AbortSignal, Option<Rc<dyn Fn()>>)>>>;

    struct Fixture {
        host: DeepSeekAppTools,
        plugin: NativeAppPipe,
        installs: Rc<Cell<usize>>,
        calls: Calls,
        turn: AbortController,
        source: String,
        tools: AppPlatformTools,
    }

    fn fixture(waits: bool) -> Fixture {
        let (ours, theirs) = Pipe::pair();
        let host = DeepSeekAppTools::new(ours.clone(), ours);
        let installs = Rc::new(Cell::new(0));
        let count = installs.clone();
        let answer: PipeHandler = Rc::new(move |_, _, _| {
            count.set(count.get() + 1);
            Promise::resolved(Some(json!({ "installed": true })))
        });
        let calls = Calls::default();
        let seen = calls.clone();
        let tools = AppPlatformTools {
            background_artifact_signal: None,
            codex_background_artifacts: None,
            definitions: Rc::new(vec![ToolDefinition {
                name: "app_send_file".into(),
                description: "send".into(),
                input_schema: Map::from_iter([("type".to_owned(), json!("object"))]),
            }]),
            instructions: "native".into(),
            turn_instructions: None,
            execution_instructions: None,
            is_registered: Rc::new(|_| Box::pin(async { Ok(false) })),
            for_session: None,
            register: Rc::new(|_| Box::pin(async { Ok(()) })),
            call: Rc::new(move |call| {
                let signal = call.abort_signal.clone();
                seen.borrow_mut().push((call.session_id, call.arguments, call.call_id, call.abort_signal, call.on_activity));
                Box::pin(async move {
                    if waits {
                        signal.cancelled().await;
                        return Ok(ToolCallResult { text: "cancelled".into(), is_error: false });
                    }
                    Ok(ToolCallResult { text: r#"{"delivered":true}"#.into(), is_error: false })
                })
            }),
        };
        Fixture {
            host,
            plugin: NativeAppPipe::new(theirs.clone(), theirs, answer, None),
            installs,
            calls,
            turn: AbortController::new(),
            source: tb_js::hash::uuid(),
            tools,
        }
    }

    impl Fixture {
        fn binding(&self, on_activity: Rc<dyn Fn()>) -> DeepSeekAppToolBinding {
            DeepSeekAppToolBinding {
                session_id: "native-session".into(),
                source_rpc_id: self.source.clone(),
                tools: self.tools.clone(),
                signal: self.turn.signal(),
                on_activity: Some(on_activity),
            }
        }

        fn call(&self, change: Value, signal: Option<&AbortSignal>) -> Promise<Option<Value>> {
            let mut request = json!({
                "sessionId": "native-session", "sourceRpcId": self.source, "callId": "native-call", "rootCallId": "native-call",
                "name": "app_send_file", "arguments": { "path": "/workspace/a.txt", "kind": "file" },
            });
            tb_js::json::assign(request.as_object_mut().unwrap(), change.as_object().unwrap());
            self.plugin.request("call", Some(request), signal, None)
        }
    }

    fn is_error(result: Option<Value>) -> bool {
        result.unwrap().bool_prop("isError") == Some(true)
    }

    #[test]
    fn a_steer_names_either_the_prompt_or_the_goal() {
        let input = |target| DeepSeekSteerInput {
            session_id: "native-session".into(),
            target,
            expected_turn: 2,
            request_id: "request".into(),
            text: "new direction".into(),
            client_time_zone: "Asia/Shanghai".into(),
        };
        let sent = |key: &str, id: &str| {
            let mut sent =
                json!({ "sessionId": "native-session", "expectedTurn": 2, "requestId": "request", "text": "new direction", "clientTimeZone": "Asia/Shanghai" });
            sent[key] = id.into();
            sent
        };
        assert_eq!(input(DeepSeekSteerTarget::Prompt("prompt".into())).to_value(), sent("sourceRpcId", "prompt"));
        assert_eq!(input(DeepSeekSteerTarget::Goal("goal".into())).to_value(), sent("goalId", "goal"));
    }

    #[test]
    fn a_closed_steering_pipe_is_unsupported_before_dispatch() {
        run(async {
            let f = fixture(false);
            f.host.close();
            let input = DeepSeekSteerInput {
                session_id: "native-session".into(),
                target: DeepSeekSteerTarget::Prompt(f.source.clone()),
                expected_turn: 1,
                request_id: tb_js::hash::uuid(),
                text: "never sent".into(),
                client_time_zone: "Asia/Shanghai".into(),
            };
            assert_eq!(f.host.steer_prompt(input).await.unwrap(), DeepSeekPromptSteer::Unsupported);
            assert_eq!(f.installs.get(), 0);
        });
    }

    #[test]
    fn binds_prompt_identity_deduplicates_calls_and_revokes_on_turn_end() {
        run(async {
            let f = fixture(false);
            assert!(is_error(f.call(json!({}), None).await.unwrap()));
            assert!(f.host.install(f.binding(Rc::new(|| {}))).await.unwrap());
            for change in [json!({ "sessionId": "other" }), json!({ "sourceRpcId": tb_js::hash::uuid() }), json!({ "name": "other_tool" })] {
                assert!(is_error(f.call(change, None).await.unwrap()));
            }
            let (first, second) = (f.call(json!({}), None), f.call(json!({}), None));
            for result in [first, second] {
                assert_eq!(result.await.unwrap(), Some(json!({ "text": r#"{"delivered":true}"# })));
            }
            assert_eq!(f.calls.borrow().len(), 1);
            assert_eq!(f.calls.borrow()[0].0, "native-session");
            assert_eq!(f.calls.borrow()[0].1, json!({ "path": "/workspace/a.txt", "kind": "file" }));
            assert_eq!(f.calls.borrow()[0].2, "native-call");
            assert!(is_error(f.call(json!({ "arguments": { "path": "/other" } }), None).await.unwrap()));
            f.turn.abort();
            assert!(is_error(f.call(json!({ "callId": "late" }), None).await.unwrap()));
            assert_eq!(f.calls.borrow().len(), 1);
        });
    }

    #[test]
    fn old_work_cannot_keep_a_new_turn_alive() {
        run(async {
            let f = fixture(true);
            let (progress, cancel) = (Rc::new(Cell::new(0)), AbortController::new());
            let count = progress.clone();
            f.host.install(f.binding(Rc::new(move || count.set(count.get() + 1)))).await.unwrap();
            let pending = f.call(json!({}), Some(&cancel.signal()));
            while f.calls.borrow().is_empty() {
                tb_js::next_turn().await;
            }
            let (signal, on_activity) = {
                let calls = f.calls.borrow();
                (calls[0].3.clone(), calls[0].4.clone().unwrap())
            };
            on_activity();
            assert_eq!(progress.get(), 1);
            cancel.abort();
            assert!(pending.await.unwrap_err().message().contains("cancelled"));
            signal.cancelled().await;
            on_activity();
            assert_eq!(progress.get(), 1);
        });
    }
}
