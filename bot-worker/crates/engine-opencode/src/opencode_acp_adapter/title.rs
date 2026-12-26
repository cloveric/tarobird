//! The adapter's part of `opencode_title`: which model and workspace, and the
//! end of every title server with the adapter.
use std::rc::Rc;

use async_trait::async_trait;
use tb_engine_api::{AdapterResponse, OpenTitleInput, SideMessage, SideSession};
use tb_js::{AbortSignal, Promise, Res, bail, hash};

use super::OpenCodeAcpAdapter;
use super::parse::{Permission, find_config_option};
use crate::opencode_title::{OpenCodeTitleOptions, OpenCodeTitleServer, open_opencode_title};

struct OpenCodeTitleSession {
    native_id: String,
    adapter: OpenCodeAcpAdapter,
    title: Rc<OpenCodeTitleServer>,
}

#[async_trait(?Send)]
impl SideSession for OpenCodeTitleSession {
    fn native_id(&self) -> &str {
        &self.native_id
    }

    /// Only the text is sent. Attachments, App tools and turn instructions
    /// have no place in this call.
    async fn send(&self, input: SideMessage) -> Res<AdapterResponse> {
        let title = self.title.clone();
        let text = Promise::start(async move { title.ask(&input.text, &input.abort_signal).await }).await?;
        Ok(AdapterResponse { text, ..AdapterResponse::default() })
    }

    async fn dispose(&self) -> Res {
        self.adapter.close_title(self.title.clone()).await
    }
}

impl OpenCodeAcpAdapter {
    pub(super) async fn open_title(self, input: OpenTitleInput) -> Res<Rc<dyn SideSession>> {
        if self.0.destroyed.get() {
            bail!("expired");
        }
        // The conversation's model while its process is up; otherwise the Bot's, or OpenCode's own default.
        let live = self.worker(&input.source_session_id);
        let model = live.and_then(|worker| find_config_option(&worker.config_options.borrow(), "model", "model")?.current_value.clone());
        let model = match model {
            Some(model) => Some(model),
            None => self.load_runtime_config(None, None).await?.model,
        };
        let workspace = self.workspace(input.workspace_override.as_deref());
        if self.0.destroyed.get() {
            bail!("expired");
        }
        let options = OpenCodeTitleOptions {
            executable: self.0.executable.clone(),
            env: self.build_spawn_env(Permission::ReadOnly, &workspace, &[]),
            cwd: workspace,
            model,
            signal: Some(AbortSignal::any([self.0.retiring.signal()].into_iter().chain(input.abort_signal))),
            spawn_fn: self.0.spawn_fn.clone(),
            kill_process_tree_fn: self.0.kill_process_tree_fn.clone(),
        };
        let adapter = self.clone();
        let pending = Promise::start(async move {
            let title = Rc::new(open_opencode_title(options).await?);
            adapter.0.titles.borrow_mut().push(title.clone());
            Ok(title)
        });
        self.0.opening_titles.borrow_mut().push(pending.clone());
        let opened = pending.clone().await;
        self.0.opening_titles.borrow_mut().retain(|known| !known.same(&pending));
        let title = opened?;
        if self.0.destroyed.get() {
            self.close_title(title).await?;
            bail!("expired");
        }
        Ok(Rc::new(OpenCodeTitleSession { native_id: format!("opencode-title-{}", hash::uuid()), adapter: self, title }))
    }

    pub(super) fn close_title(&self, title: Rc<OpenCodeTitleServer>) -> Promise<()> {
        let adapter = self.clone();
        Promise::start(async move {
            let ended = title.dispose().await;
            adapter.0.titles.borrow_mut().retain(|open| !Rc::ptr_eq(open, &title));
            ended
        })
    }
}
