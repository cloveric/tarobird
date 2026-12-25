//! The adapter's part of `antigravity_title`: which model, level and
//! workspace, and the end of every title process with the adapter.
use std::cell::RefCell;
use std::rc::Rc;

use async_trait::async_trait;
use futures_util::future::join_all;
use tb_engine_api::{AdapterResponse, OpenTitleInput, SideMessage, SideSession};
use tb_engine_kit::Platform;
use tb_engine_kit::command_invocation::build_command_invocation;
use tb_engine_kit::paths::HOST;
use tb_js::{AbortController, AbortSignal, Promise, Res, bail, hash};

use super::Adapter;
use super::parse::find_option;
use crate::antigravity_title::{AntigravityTitleOptions, AntigravityTitleServer, open_antigravity_title};

type Title = Rc<AntigravityTitleServer>;

/// The title processes of one adapter.
#[derive(Default)]
pub struct Titles {
    open: RefCell<Vec<Title>>,
    opening: RefCell<Vec<Promise<Title>>>,
    /// Ends the ones that are still starting when the adapter goes away.
    retiring: AbortController,
}

struct AgyTitleSession {
    native_id: String,
    adapter: Rc<Adapter>,
    title: Title,
}

#[async_trait(?Send)]
impl SideSession for AgyTitleSession {
    fn native_id(&self) -> &str {
        &self.native_id
    }

    /// Only the text is sent. Attachments, App tools and turn instructions
    /// have no place in this call.
    async fn send(&self, input: SideMessage) -> Res<AdapterResponse> {
        let title = self.title.clone();
        let (text, usage) = Promise::start(async move { title.ask(&input.text, &input.abort_signal).await }).await?;
        Ok(AdapterResponse { text, usage, ..AdapterResponse::default() })
    }

    async fn dispose(&self) -> Res {
        self.adapter.close_title(self.title.clone()).await
    }
}

impl Adapter {
    /// A title is one model call without tools in an `agy acp` process of its
    /// own; the conversation's process and session are not used.
    pub async fn open_title_session(self: &Rc<Self>, input: OpenTitleInput) -> Res<Rc<dyn SideSession>> {
        if self.destroyed.get() {
            bail!("expired");
        }
        // The conversation's model while its process is up; otherwise the Bot's, or agy's own default.
        let worker = self.live_worker(&input.source_session_id);
        let live = worker.as_ref().and_then(|worker| {
            let options = worker.config_options.borrow();
            let current = |id| find_option(&options, id).and_then(|option| option.current_value.clone());
            current("model").filter(|model| !model.is_empty()).map(|model| (Some(model), current("thought_level")))
        });
        let (model, effort) = match live {
            Some(chosen) => chosen,
            None => {
                let config = self.load_runtime_config().await?;
                (config.model, config.effort.map(|effort| effort.as_str().to_owned()))
            }
        };
        let own = worker.as_ref().map_or(&self.options.workspace_path, |worker| &worker.workspace_path);
        let workspace = HOST.resolve(&[input.workspace_override.as_ref().unwrap_or(own)]);
        // The same workspace arguments as the conversation's process: agy keeps a small file for each new combination.
        let (command, args) = build_command_invocation(&self.executable, &["acp", "--add-dir", &workspace], Platform::current());
        let options = AntigravityTitleOptions {
            command,
            args,
            env: (*self.child_env).clone(),
            cwd: workspace,
            model,
            effort,
            signal: Some(AbortSignal::any([self.titles.retiring.signal()].into_iter().chain(input.abort_signal))),
            spawn_fn: self.spawn_fn.clone(),
            kill_process_tree_fn: self.kill_process_tree.clone(),
            list_listeners: self.options.title_listeners_fn.clone(),
        };
        let adapter = self.clone();
        let pending = Promise::start(async move {
            let title = Rc::new(open_antigravity_title(options).await?);
            adapter.titles.open.borrow_mut().push(title.clone());
            Ok(title)
        });
        self.titles.opening.borrow_mut().push(pending.clone());
        let opened = pending.clone().await;
        self.titles.opening.borrow_mut().retain(|known| !known.same(&pending));
        let title = opened?;
        if self.destroyed.get() {
            self.close_title(title).await?;
            bail!("expired");
        }
        Ok(Rc::new(AgyTitleSession { native_id: format!("agy-title-{}", hash::uuid()), adapter: self.clone(), title }))
    }

    fn close_title(self: &Rc<Self>, title: Title) -> Promise<()> {
        let adapter = self.clone();
        Promise::start(async move {
            let ended = title.dispose().await;
            adapter.titles.open.borrow_mut().retain(|open| !Rc::ptr_eq(open, &title));
            ended
        })
    }

    /// Ends every title process, also those that are still starting.
    pub fn close_titles(self: &Rc<Self>) -> Promise<()> {
        self.titles.retiring.abort();
        let (opening, open) = (self.titles.opening.borrow().clone(), self.titles.open.borrow().clone());
        let closing: Vec<_> = open.into_iter().map(|title| self.close_title(title)).collect();
        let adapter = self.clone();
        Promise::start(async move {
            join_all(closing).await;
            for title in join_all(opening).await.into_iter().flatten() {
                let _ = adapter.close_title(title).await;
            }
            Ok(())
        })
    }
}
