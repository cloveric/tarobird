//! A conversation surface that records what it is given, and a Bot folder that
//! is removed with the guard.
#![allow(dead_code, reason = "every test file uses a part of it")]
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::future::Future;
use std::rc::Rc;

use async_trait::async_trait;
use bytes::Bytes;
use tb_core_api::{Card, Channel, CoreChannel, InactiveQuestion, SendInput, SendOptions, ServiceRuntime};
use tb_js::json::stringify;
use tb_js::promise::LocalFuture;
use tb_js::{JsError, Res, Value, obj};
use tb_media::message_normalizer::ChatMode;

pub fn local<T>(test: impl Future<Output = T>) -> T {
    run(false, test)
}
/// With a clock that jumps to the next timer whenever nothing else is to do.
pub fn paused<T>(test: impl Future<Output = T>) -> T {
    run(true, test)
}
fn run<T>(paused: bool, test: impl Future<Output = T>) -> T {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().start_paused(paused).build().unwrap();
    tokio::task::LocalSet::new().block_on(&runtime, test)
}

pub struct TempRoot(pub String);
impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
/// A new folder and the Bot folder `<folder>/bot` in it.
pub fn temp() -> (TempRoot, String) {
    thread_local!(static COUNT: Cell<u32> = const { Cell::new(0) });
    COUNT.set(COUNT.get() + 1);
    let thread = std::thread::current();
    let name: String = thread.name().unwrap_or("test").replace(|ch: char| !ch.is_ascii_alphanumeric(), "-");
    let root = std::env::temp_dir().join(format!("tb-delivery-{}-{name}-{}", std::process::id(), COUNT.get()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("bot").join("workspace")).unwrap();
    let root = std::fs::canonicalize(root).unwrap().to_str().unwrap().trim_start_matches(r"\\?\").to_owned();
    let state = tb_js::path::join(&[&root, "bot"]);
    (TempRoot(root), state)
}

pub fn write(path: &str, body: impl AsRef<[u8]>) -> String {
    std::fs::create_dir_all(tb_js::path::dirname(path)).unwrap();
    std::fs::write(path, body).unwrap();
    path.to_owned()
}

pub type Hook = Rc<dyn Fn(usize, &SendInput) -> LocalFuture<'static, Res>>;
/// Gives the key of the upload with this number.
pub type UploadHook = Rc<dyn Fn(usize) -> Res<Option<String>>>;

#[derive(Default)]
pub struct TestChannel {
    /// `{ to, content, options }` of every call or `{ refused: kinds }`, and
    /// `{ upload: content }` of every picture stored for a card.
    pub sent: RefCell<Vec<Value>>,
    /// Runs before a send counts, with the number of the call; an error fails it.
    pub before_send: RefCell<Option<Hook>>,
    pub on_upload: RefCell<Option<UploadHook>>,
    /// `(message id, file key)` of every file that was fetched.
    pub fetched: RefCell<Vec<(String, String)>>,
    /// `(message id, card)`
    pub updates: RefCell<Vec<(String, Value)>>,
    pub fail_updates: Cell<bool>,
    pub recalled: RefCell<Vec<String>>,
    pub files: RefCell<HashMap<String, Res<Bytes>>>,
    pub closed: RefCell<Vec<Value>>,
    pub closes: Cell<bool>,
    pub folders: RefCell<Option<Res<Vec<String>>>>,
    calls: Cell<usize>,
    uploads: Cell<usize>,
}

impl TestChannel {
    pub fn new() -> Rc<Self> {
        Rc::default()
    }
    pub fn channel(self: &Rc<Self>) -> Channel {
        self.clone()
    }
    pub fn on_send(&self, hook: impl Fn(usize, &SendInput) -> LocalFuture<'static, Res> + 'static) {
        *self.before_send.borrow_mut() = Some(Rc::new(hook));
    }
    /// Fails every send for which `fails` is true.
    pub fn fail_sends(&self, fails: impl Fn(usize, &SendInput) -> bool + 'static) {
        self.on_send(move |index, input| {
            let failed = fails(index, input);
            Box::pin(async move { if failed { Err(JsError::new("send refused")) } else { Ok(()) } })
        });
    }
    pub fn calls(&self) -> usize {
        self.calls.get()
    }
    /// What was sent, without the refused calls.
    pub fn contents(&self) -> Vec<Value> {
        self.sent.borrow().iter().filter_map(|sent| sent.get("content").cloned()).collect()
    }
    /// The texts and Markdown that were sent.
    pub fn texts(&self) -> Vec<String> {
        let text = |content: Value| content.get("markdown").or(content.get("text")).and_then(Value::as_str).map(str::to_owned);
        self.contents().into_iter().filter_map(text).collect()
    }
    pub fn all(&self) -> String {
        stringify(&Value::Array(self.sent.borrow().clone()))
    }
}

/// The text of a file, or the size of a long one.
fn describe_file(body: &Bytes) -> String {
    if body.len() > 100 { format!("<{} bytes>", body.len()) } else { String::from_utf8_lossy(body).into_owned() }
}

/// The second argument of `channel.send` as the original has it. Files are given
/// by their text.
pub fn describe(input: &SendInput) -> Value {
    match input {
        SendInput::Text(text) => obj! { "text": text.as_str() },
        SendInput::Markdown(text) => obj! { "markdown": text.as_str() },
        SendInput::Card(card) => obj! { "card": card.body.clone() },
        SendInput::Post(post) => obj! { "post": post.clone() },
        SendInput::Widget(widget) => obj! { "widget": widget.clone() },
        SendInput::Media { kind, source, file_name, caption } => {
            let source = describe_file(source);
            let mut content = obj! { "markdown" ?: caption.as_deref() };
            content[kind.as_str()] = obj! { "source": source, "fileName" ?: file_name.as_deref() };
            content
        }
    }
}

#[async_trait(?Send)]
impl CoreChannel for TestChannel {
    async fn send(&self, to: &str, input: SendInput, options: SendOptions) -> Res<String> {
        let index = self.calls.get();
        self.calls.set(index + 1);
        let hook = self.before_send.borrow().clone();
        let content = describe(&input);
        if let Some(hook) = hook
            && let Err(error) = hook(index, &input).await
        {
            let kinds: Vec<&String> = content.as_object().unwrap().keys().collect();
            self.sent.borrow_mut().push(obj! { "refused": tb_js::json!(kinds) });
            return Err(error);
        }
        let options = obj! { "replyTo" ?: options.reply_to, "replyInThread" ?: options.reply_in_thread.then_some(true) };
        self.sent.borrow_mut().push(obj! { "to": to, "content": content, "options": options });
        Ok(format!("msg_{}", index + 1))
    }
    async fn update_card(&self, message_id: &str, card: Card, _: bool) -> Res {
        if self.fail_updates.get() {
            return Err(JsError::new("update refused"));
        }
        self.updates.borrow_mut().push((message_id.to_owned(), card.body));
        Ok(())
    }
    async fn recall_message(&self, message_id: &str) -> Res {
        self.recalled.borrow_mut().push(message_id.to_owned());
        Ok(())
    }
    async fn group_workspaces(&self, _: &str) -> Res<Vec<String>> {
        self.folders.borrow().clone().unwrap_or_else(|| Ok(Vec::new()))
    }
    async fn add_reaction(&self, _: &str, _: &str) -> Res<String> {
        Ok("reaction".into())
    }
    async fn remove_reaction(&self, _: &str, _: &str) -> Res {
        Ok(())
    }
    async fn remove_reaction_by_emoji(&self, _: &str, _: &str) -> Res<bool> {
        Ok(true)
    }
    async fn upload_image(&self, body: Bytes) -> Res<Option<String>> {
        let index = self.uploads.replace(self.uploads.get() + 1);
        self.sent.borrow_mut().push(obj! { "upload": describe_file(&body) });
        let hook = self.on_upload.borrow().clone();
        hook.map_or_else(|| Ok(Some(format!("att_{}", index + 1))), |hook| hook(index))
    }
    async fn download_message_resource(&self, message_id: &str, file_key: &str) -> Res<Bytes> {
        self.fetched.borrow_mut().push((message_id.to_owned(), file_key.to_owned()));
        self.download_resource(file_key).await
    }
    async fn download_resource(&self, file_key: &str) -> Res<Bytes> {
        self.files.borrow().get(file_key).cloned().unwrap_or_else(|| Err(JsError::new("missing resource")))
    }
    async fn close_inactive_question(&self, input: InactiveQuestion) -> Res<bool> {
        let question = obj! { "chatId": input.chat_id, "messageId": input.message_id, "requestId": input.request_id, "card": input.card.body };
        self.closed.borrow_mut().push(question);
        Ok(self.closes.get())
    }
    async fn get_chat_mode(&self, _: &str) -> Res<ChatMode> {
        Ok(ChatMode::P2p)
    }
}

pub fn runtime() -> ServiceRuntime {
    ServiceRuntime::new(None)
}
