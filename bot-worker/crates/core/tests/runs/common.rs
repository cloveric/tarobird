//! A scripted conversation of the App and what the tests share.
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use tb_core::run_card::RunCardInput;
pub use tb_core_api::Card;
use tb_core_api::{CoreChannel, MessageId, SendInput, SendOptions};
use tb_engine_api::{EngineStreamEvent, Locale, ScopedEvent};
use tb_js::json::{Map, ValueExt, json, stringify};
use tb_js::promise::LocalFuture;
use tb_js::{JsError, Res, Value, bail, hash, time};
use tb_media::message_normalizer::ChatMode;

/// Runs on one thread, with the real clock: for work with files.
pub fn real(work: impl Future<Output = ()>) {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    tokio::task::LocalSet::new().block_on(&runtime, work);
}

/// Runs on one thread with a clock that moves only when nothing else is left
/// to do.
pub fn paused(work: impl Future<Output = ()>) {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().start_paused(true).build().expect("runtime");
    tokio::task::LocalSet::new().block_on(&runtime, work);
}

pub async fn sleep(ms: u64) {
    tokio::time::sleep(Duration::from_millis(ms)).await;
}

/// Lets everything that can run now do so, without moving the clock.
pub async fn settle() {
    for _ in 0..100 {
        tokio::task::yield_now().await;
    }
}

/// `vi.advanceTimersByTimeAsync(ms)`: every timer up to then ends in its turn,
/// because the clock moves on to the next one only when nothing is left to do.
pub async fn advance(ms: u64) {
    settle().await;
    sleep(ms).await;
    settle().await;
}

#[derive(Clone, Debug)]
pub enum Call {
    Send { to: String, input: SendInput, options: SendOptions, id: String },
    Update { id: String, card: Card, plan: bool },
    Recall(String),
}

impl Call {
    pub fn card(&self) -> Option<&Card> {
        match self {
            Call::Send { input: SendInput::Card(card), .. } | Call::Update { card, .. } => Some(card),
            _ => None,
        }
    }
    pub fn text(&self) -> Option<&str> {
        match self {
            Call::Send { input: SendInput::Text(text) | SendInput::Markdown(text), .. } => Some(text),
            _ => None,
        }
    }
}

type Answer = Rc<dyn Fn(usize, &Call) -> LocalFuture<'static, Res>>;

/// Records every call; `answer` decides when it ends and whether it fails.
#[derive(Default)]
pub struct Fake {
    pub calls: RefCell<Vec<Call>>,
    pub answer: RefCell<Option<Answer>>,
    pub on_call: RefCell<Option<Rc<dyn Fn(&Call)>>>,
    pub outcomes: RefCell<Vec<Value>>,
    /// The folder chosen for the conversation in the App.
    pub workspace: RefCell<Option<String>>,
    /// What the App shows of each message, in the order they were sent.
    messages: RefCell<Vec<(String, Call)>>,
    sent: Cell<usize>,
}

impl Fake {
    pub fn new() -> Rc<Self> {
        Rc::new(Self::default())
    }
    pub fn answering(answer: impl Fn(usize, &Call) -> LocalFuture<'static, Res> + 'static) -> Rc<Self> {
        let fake = Self::new();
        *fake.answer.borrow_mut() = Some(Rc::new(answer));
        fake
    }
    /// Fails the calls for which `fails` is true.
    pub fn failing(fails: impl Fn(&Call) -> bool + 'static) -> Rc<Self> {
        Self::answering(move |_, call| {
            let failed = fails(call);
            Box::pin(async move { if failed { bail!("busy") } else { Ok(()) } })
        })
    }
    async fn call(&self, call: Call) -> Res {
        let index = self.calls.borrow().len();
        self.calls.borrow_mut().push(call.clone());
        let hook = self.on_call.borrow().clone();
        if let Some(hook) = hook {
            hook(&call);
        }
        let answer = self.answer.borrow().clone();
        if let Some(answer) = answer {
            answer(index, &call).await?;
        }
        let mut messages = self.messages.borrow_mut();
        match &call {
            Call::Send { id, .. } => messages.push((id.clone(), call.clone())),
            Call::Recall(id) => messages.retain(|(known, _)| known != id),
            Call::Update { id, .. } => match messages.iter_mut().find(|(known, _)| known == id) {
                Some((_, shown)) => *shown = call.clone(),
                None => messages.push((id.clone(), call.clone())),
            },
        }
        Ok(())
    }
    /// The cards the user sees.
    pub fn visible(&self) -> Vec<Card> {
        self.messages.borrow().iter().filter_map(|(_, call)| call.card().cloned()).collect()
    }
    /// The card of one message.
    pub fn shown(&self, id: &str) -> Card {
        self.messages.borrow().iter().find(|(known, _)| known == id).and_then(|(_, call)| call.card().cloned()).expect("a visible card")
    }
    /// The card of the last update.
    pub fn last(&self) -> Card {
        self.updates().pop().expect("an update").1
    }
    /// The updates so far: the id of the message and the card.
    pub fn updates(&self) -> Vec<(String, Card)> {
        let calls = self.calls.borrow();
        calls.iter().filter_map(|call| if let Call::Update { id, card, .. } = call { Some((id.clone(), card.clone())) } else { None }).collect()
    }
    pub fn sent_cards(&self) -> Vec<Card> {
        self.calls
            .borrow()
            .iter()
            .filter_map(|call| if let Call::Send { input: SendInput::Card(card), .. } = call { Some(card.clone()) } else { None })
            .collect()
    }
    pub fn texts(&self) -> Vec<String> {
        self.calls.borrow().iter().filter_map(|call| call.text().map(str::to_owned)).collect()
    }
    pub fn recalled(&self) -> Vec<String> {
        self.calls.borrow().iter().filter_map(|call| if let Call::Recall(id) = call { Some(id.clone()) } else { None }).collect()
    }
}

#[async_trait(?Send)]
impl CoreChannel for Fake {
    async fn send(&self, to: &str, input: SendInput, options: SendOptions) -> Res<MessageId> {
        self.sent.set(self.sent.get() + 1);
        let id = format!("sent-{}", self.sent.get());
        self.call(Call::Send { to: to.to_owned(), input, options, id: id.clone() }).await?;
        Ok(id)
    }
    async fn update_card(&self, message_id: &str, card: Card, run_plan_refresh: bool) -> Res {
        self.call(Call::Update { id: message_id.to_owned(), card, plan: run_plan_refresh }).await
    }
    async fn recall_message(&self, message_id: &str) -> Res {
        self.call(Call::Recall(message_id.to_owned())).await
    }
    fn record_turn_outcome(&self, outcome: Value) {
        self.outcomes.borrow_mut().push(outcome);
    }
    async fn conversation_workspace(&self, _: &str) -> Res<Option<String>> {
        Ok(self.workspace.borrow().clone())
    }
    async fn add_reaction(&self, _: &str, _: &str) -> Res<String> {
        bail!("no reactions here")
    }
    async fn remove_reaction(&self, _: &str, _: &str) -> Res {
        bail!("no reactions here")
    }
    async fn remove_reaction_by_emoji(&self, _: &str, _: &str) -> Res<bool> {
        bail!("no reactions here")
    }
    async fn download_resource(&self, _: &str) -> Res<Bytes> {
        Err(JsError::new("no files here"))
    }
    async fn get_chat_mode(&self, _: &str) -> Res<ChatMode> {
        bail!("no chat mode here")
    }
}

/// `digest` of the generator; the text itself with `RUN_CARD_FULL=1`.
pub fn digest(text: &str) -> String {
    if std::env::var("RUN_CARD_FULL").is_ok_and(|full| full == "1") { text.to_owned() } else { hash::sha256_hex(text)[..10].to_owned() }
}

pub fn sorted(value: &Value) -> Value {
    match value {
        Value::Array(items) => items.iter().map(sorted).collect(),
        Value::Object(map) => {
            let mut entries: Vec<_> = map.iter().map(|(key, value)| (key.clone(), sorted(value))).collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            Value::Object(entries.into_iter().collect::<Map<_, _>>())
        }
        other => other.clone(),
    }
}

/// The recorded results have one fixed current time; every later moment here
/// stands for it.
fn at_recorded_time(value: &mut Value, started: i64, recorded: i64) {
    match value {
        Value::Array(items) => items.iter_mut().for_each(|item| at_recorded_time(item, started, recorded)),
        Value::Object(map) => map.values_mut().for_each(|item| at_recorded_time(item, started, recorded)),
        Value::Number(number) if number.as_f64().is_some_and(|number| (started as f64..=time::now_ms() as f64).contains(&number)) => *value = json!(recorded),
        _ => {}
    }
}

/// The card as the original builds it, with `appRun` but without its id.
pub fn card_text(card: &Card, started: i64, recorded: i64) -> String {
    let run = card.run.as_ref().map(|run| {
        let mut map = Map::new();
        let mut summary = json!(run.summary);
        summary.as_object_mut().unwrap().remove("id");
        map.insert("summary".into(), summary);
        if run.goal_turn_ended {
            map.insert("goalTurnEnded".into(), true.into());
        }
        if let Some(outcome) = &run.run_outcome {
            let mut value = json!({ "reason": outcome.reason });
            if let Some(limit) = outcome.limit_minutes {
                value["limitMinutes"] = json!(limit);
            }
            map.insert("runOutcome".into(), value);
        }
        if run.background {
            map.insert("background".into(), true.into());
        }
        map.insert("entries".into(), json!(run.entries));
        let mut run = sorted(&Value::Object(map));
        at_recorded_time(&mut run, started, recorded);
        run
    });
    format!("{}\n{}", stringify(&card.body), run.map_or("undefined".to_owned(), |run| stringify(&run)))
}

/// An adapter says explicitly what the original leaves out: thoughts and
/// progress continue unless `delta` is false.
pub fn event(value: &Value) -> EngineStreamEvent {
    fn complete(event: &mut Value) {
        if matches!(event.str_prop("type"), Some("thinking" | "tool_progress")) && event.prop("delta").is_none() {
            event["delta"] = json!(true);
        }
    }
    let mut value = value.clone();
    complete(&mut value);
    if let Some(inner) = value.get_mut("event") {
        complete(inner);
    }
    let null = |value: &Value| value.prop("toolInput").is_some_and(Value::is_null).then_some(Value::Null);
    let (outer, inner) = (null(&value), value.prop("event").and_then(null));
    let mut event = serde_json::from_value(value.clone()).unwrap_or_else(|error| panic!("{error}: {}", stringify(&value)));
    match &mut event {
        EngineStreamEvent::ToolUse(tool) | EngineStreamEvent::PermissionRequest(tool) => tool.tool_input = tool.tool_input.take().or(outer),
        EngineStreamEvent::Scoped(scoped) => {
            if let ScopedEvent::ToolUse(tool) | ScopedEvent::PermissionRequest(tool) = &mut scoped.event {
                tool.tool_input = tool.tool_input.take().or(inner);
            }
        }
        _ => {}
    }
    event
}

/// A text piece of a streamed answer.
pub fn says(text: &str) -> EngineStreamEvent {
    event(&json!({ "type": "assistant_text", "text": text, "delta": true }))
}

pub fn body(card: &Card) -> String {
    stringify(&card.body)
}

/// What the card shows, without the summary in lists of conversations.
pub fn elements(card: &Card) -> String {
    stringify(&card.body["body"])
}

/// The phase of the run as the card gives it.
pub fn phase(card: &Card) -> String {
    json!(card.run.as_ref().expect("a run").summary.phase).as_str().unwrap().to_owned()
}

/// The folder of a Bot, removed at the end.
pub struct Folder(String);

impl Folder {
    pub fn new() -> Self {
        let path = std::fs::canonicalize(std::env::temp_dir()).expect("a temporary folder").join(format!("tb-core-{}", hash::uuid()));
        std::fs::create_dir_all(&path).expect("a new folder");
        Self(path.to_string_lossy().into_owned())
    }
    pub fn path(&self, name: &str) -> String {
        tb_js::path::join(&[&self.0, name])
    }
    pub fn write(&self, name: &str, value: &Value) {
        std::fs::write(self.path(name), stringify(value)).expect("a written file");
    }
    /// What happened, as the Bot recorded it.
    pub fn timeline(&self) -> Vec<Value> {
        let text = std::fs::read_to_string(self.path("timeline.log.jsonl")).unwrap_or_default();
        text.lines().map(|line| tb_js::json::parse(line).expect("a line of JSON")).collect()
    }
}

impl std::ops::Deref for Folder {
    type Target = str;
    fn deref(&self) -> &str {
        &self.0
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `vi.waitFor`
pub async fn until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..2_000 {
        if done() {
            return;
        }
        sleep(5).await;
    }
    panic!("never happened: {what}");
}

/// A private conversation without a message to reply to, in English.
pub fn input(channel: Rc<Fake>) -> RunCardInput {
    RunCardInput {
        channel,
        chat_id: "chat-1".to_owned(),
        conversation_key: "lark:chat-1".to_owned(),
        group: false,
        group_discussion: false,
        teamwork_input: false,
        reply_to: None,
        reply_in_thread: false,
        locale: Locale::En,
        existing_card: None,
        goal_objective: None,
        element_stream: true,
        abort_signal: None,
        settled_by_delivery_ack: false,
    }
}
