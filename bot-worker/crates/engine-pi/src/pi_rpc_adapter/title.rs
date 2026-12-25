//! A conversation title, asked in a process of its own.
use std::rc::Rc;

use async_trait::async_trait;
use tb_config::pi_models::decode_pi_model;
use tb_engine_api::{AdapterResponse, OpenTitleInput, SideMessage, SideSession};
use tb_js::{AbortSignal, Res, hash};

use super::{Adapter, destroyed_error};
use crate::pi_rpc_protocol::PiModelRef;
use crate::pi_title::{PiTitleOptions, PiTitleProcess, open_pi_title};

impl Adapter {
    pub(super) async fn open_title_session(self: &Rc<Self>, input: OpenTitleInput) -> Res<Rc<dyn SideSession>> {
        // A Bot that is stopping is not an engine that cannot write titles: the caller reports a plain failure.
        self.assert_usable()?;
        let cwd = self.resolve_workspace(input.workspace_override.as_deref()).await?;
        // The conversation's model while its process is up; otherwise the Bot's default, or Pi's own.
        // Read from memory and the Bot's configuration only: the session and its process are not asked.
        let live = self.workers.get(&input.source_session_id).and_then(|worker| worker.state.borrow().model_ref());
        let model = match live {
            Some(live) => Some(live),
            None => {
                let configured = self.load_runtime(None).await?.bot_model;
                configured.as_deref().and_then(decode_pi_model).map(|(provider, model_id)| PiModelRef::new(provider, model_id))
            }
        };
        let opening = open_pi_title(PiTitleOptions {
            launch: self.options.launch.clone(),
            cwd,
            env: self.options.child_env.clone(),
            model,
            signal: Some(AbortSignal::any(input.abort_signal.into_iter().chain([self.retiring.signal()]))),
            spawn_fn: self.options.spawn_fn.clone(),
            kill_process_tree_fn: self.options.kill_process_tree_fn.clone(),
        });
        let native_id = format!("pi-title-{}", hash::uuid());
        self.titles.set(&native_id, opening.clone());
        let title = opening.await.inspect_err(|_| drop(self.titles.remove(&native_id)))?;
        let session = PiTitleSession { adapter: self.clone(), native_id, title };
        if self.destroyed.get() {
            session.dispose().await?;
            return Err(destroyed_error());
        }
        Ok(Rc::new(session))
    }

    /// One still starting has seen `retiring` and ends itself.
    pub(super) async fn end_titles(&self) {
        let titles = self.titles.values();
        let ending = titles.into_iter().map(async |opening| {
            if let Ok(title) = opening.await {
                let _ = title.dispose().await;
            }
        });
        futures_util::future::join_all(ending).await;
    }
}

struct PiTitleSession {
    adapter: Rc<Adapter>,
    native_id: String,
    title: PiTitleProcess,
}

#[async_trait(?Send)]
impl SideSession for PiTitleSession {
    fn native_id(&self) -> &str {
        &self.native_id
    }

    /// Only the text is sent. Attachments, App tools and turn instructions have no place in this process.
    async fn send(&self, input: SideMessage) -> Res<AdapterResponse> {
        let signal = AbortSignal::any([input.abort_signal, self.adapter.retiring.signal()]);
        let answer = self.title.ask(&input.text, signal).await?;
        Ok(AdapterResponse { text: answer.text, usage: answer.usage, ..AdapterResponse::default() })
    }

    async fn dispose(&self) -> Res {
        let _ = self.title.dispose().await;
        self.adapter.titles.remove(&self.native_id);
        Ok(())
    }
}
