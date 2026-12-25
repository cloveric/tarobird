//! What the tests of the Hub's calls share: temporary directories, a Bot on a
//! scripted Hub that answers by method, and side sessions made of closures.
#![allow(dead_code, reason = "every test file uses a part of it")]
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use async_trait::async_trait;
use tb_engine_api::{AdapterResponse, SideMessage, SideSession};
use tb_gateway::channel::GatewayChannel;
use tb_js::json::ValueExt;
use tb_js::promise::LocalFuture;
use tb_js::{Res, Value, json, obj};

use crate::support::{Bot, Hub};

/// A directory that disappears with the value.
pub struct Temp(pub String);

impl Temp {
    pub fn new() -> Self {
        let parent = std::fs::canonicalize(std::env::temp_dir()).unwrap();
        let path = parent.join(format!("tb-calls-{}", tb_js::hash::uuid()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path.to_string_lossy().into_owned())
    }

    pub fn path(&self, name: &str) -> String {
        tb_js::path::join(&[&self.0, name])
    }

    pub fn directory(&self, name: &str) -> String {
        let path = self.path(name);
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    pub fn write(&self, name: &str, text: impl AsRef<[u8]>) -> String {
        let path = self.path(name);
        std::fs::create_dir_all(std::path::Path::new(&path).parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        path
    }

    pub fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.path(name)).unwrap()
    }

    pub fn names(&self, name: &str) -> Vec<String> {
        let entries = std::fs::read_dir(self.path(name)).into_iter().flatten();
        let mut names: Vec<String> = entries.map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub type Requests = Rc<RefCell<Vec<(String, Value)>>>;

/// A connected Bot whose Hub answers every request with `answer(method,
/// params)`; without an answer the request stays pending.
pub struct Connected {
    pub hub: Hub,
    pub bot: Bot,
    pub channel: GatewayChannel,
    pub requests: Requests,
}

impl Connected {
    pub async fn new(engine: &str, capabilities: &'static [&'static str], answer: impl Fn(&str, &Value) -> Option<Value> + 'static) -> Self {
        let requests: Requests = Rc::default();
        let seen = requests.clone();
        let hub = Hub::start(move |link, frame| match frame.str_prop("type") {
            Some("instance.hello") => link.ready(capabilities),
            Some("instance.request") => {
                let (method, params) = (frame.str_prop("method").unwrap().to_owned(), frame["params"].clone());
                seen.borrow_mut().push((method.clone(), params.clone()));
                if let Some(result) = answer(&method, &params) {
                    link.answer(&frame, result);
                }
            }
            _ => {}
        })
        .await;
        let bot = Bot::with(&hub.url, engine, None);
        let channel = GatewayChannel::new(bot.transport.clone()).unwrap();
        bot.ready().await;
        Self { hub, bot, channel, requests }
    }

    pub fn asked(&self, method: &str) -> Vec<Value> {
        self.requests.borrow().iter().filter(|(name, _)| name == method).map(|(_, params)| params.clone()).collect()
    }

    pub fn state(&self) -> &str {
        &self.bot.directory
    }
}

/// The direct chat `gw_chat` of `owner` with the Bot `bot`.
pub fn direct_chat() -> Value {
    obj! { "id": "gw_chat", "type": "direct", "title": "Chat", "ownerId": "owner", "botIds": vec!["bot"], "archived": false, "createdAt": 1 }
}

type SendSide = Rc<dyn Fn(SideMessage) -> LocalFuture<'static, Res<AdapterResponse>>>;
type DisposeSide = Rc<dyn Fn() -> LocalFuture<'static, Res>>;

/// A side session made of closures that counts its calls.
pub struct FakeSide {
    pub send: RefCell<SendSide>,
    pub dispose: RefCell<DisposeSide>,
    pub sent: RefCell<Vec<SideMessage>>,
    pub disposed: Cell<usize>,
}

impl FakeSide {
    pub fn new(send: impl Fn(SideMessage) -> LocalFuture<'static, Res<AdapterResponse>> + 'static) -> Rc<Self> {
        let dispose: DisposeSide = Rc::new(|| Box::pin(async { Ok(()) }));
        Rc::new(Self { send: RefCell::new(Rc::new(send)), dispose: RefCell::new(dispose), sent: RefCell::default(), disposed: Cell::new(0) })
    }

    /// Always gives this answer.
    pub fn answering(text: &str) -> Rc<Self> {
        let text = text.to_owned();
        Self::new(move |_| {
            let text = text.clone();
            Box::pin(async move { Ok(answer(text)) })
        })
    }

    pub fn on_dispose(&self, dispose: impl Fn() -> LocalFuture<'static, Res> + 'static) {
        self.dispose.replace(Rc::new(dispose));
    }
}

#[async_trait(?Send)]
impl SideSession for FakeSide {
    fn native_id(&self) -> &str {
        "temporary"
    }
    async fn send(&self, input: SideMessage) -> Res<AdapterResponse> {
        self.sent.borrow_mut().push(input.clone());
        let send = self.send.borrow().clone();
        send(input).await
    }
    async fn dispose(&self) -> Res {
        self.disposed.set(self.disposed.get() + 1);
        let dispose = self.dispose.borrow().clone();
        dispose().await
    }
}

pub fn answer(text: impl Into<String>) -> AdapterResponse {
    AdapterResponse { text: text.into(), ..AdapterResponse::default() }
}

/// Lets everything run that is ready to.
pub async fn settle() {
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
}

/// Both sides as text, so that the order of the keys counts.
#[track_caller]
pub fn same(actual: &Value, expected: &Value, what: &str) {
    assert_eq!(json::stringify(actual), json::stringify(expected), "{what}");
}

/// Answers of the hook `canSteerConversation`: the given ones in turn, then
/// the last one for ever.
pub fn steerable(channel: &GatewayChannel, answers: &[bool]) {
    let (answers, next) = (answers.to_vec(), Cell::new(0));
    let hook = move |_: String| {
        let answer = answers[next.get().min(answers.len() - 1)];
        next.set(next.get() + 1);
        Box::pin(async move { Ok(answer) }) as LocalFuture<'static, Res<bool>>
    };
    channel.hooks().can_steer_conversation.replace(Some(Rc::new(hook)));
}
