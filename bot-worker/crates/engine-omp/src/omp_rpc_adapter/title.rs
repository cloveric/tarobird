//! A conversation title, asked in a process of its own.
use async_trait::async_trait;
use tb_config::pi_models::decode_pi_model;
use tb_engine_api::{AdapterResponse, OpenTitleInput, SideMessage, SideSession};
use tb_js::{AbortSignal, Res, path};

use super::wire::omp_state_model;
use super::*;
use crate::omp_title::{OmpTitleOptions, OmpTitleProcess, open_omp_title};

impl OmpRpcAdapter {
    pub(super) async fn open_title(self, input: OpenTitleInput) -> Res<Rc<dyn SideSession>> {
        self.assert_not_destroyed()?;
        // The conversation's model while its process is up; otherwise the Bot's, or OMP's own default.
        let live = self.worker(&input.source_session_id);
        let live = live.and_then(|worker| omp_state_model(&worker.state.borrow()).map(|(provider, id)| (provider.to_owned(), id.to_owned())));
        let model = match live {
            Some(live) => Some(live),
            None => self.load_runtime_config(None).await?.model.as_deref().and_then(decode_pi_model),
        };
        let options = &self.0.options;
        let workspace = input.workspace_override.as_deref().filter(|workspace| !workspace.is_empty()).unwrap_or(&options.workspace_path);
        let opening = open_omp_title(OmpTitleOptions {
            launch: options.launch.clone(),
            cwd: path::resolve(&[workspace]),
            env: options.child_env.clone(),
            model,
            signal: Some(AbortSignal::any(input.abort_signal.into_iter().chain([self.0.retiring.signal()]))),
            spawn_fn: options.spawn_fn.clone(),
            kill_process_tree_fn: options.kill_process_tree_fn.clone(),
        });
        let native_id = format!("omp-title-{}", uuid());
        self.0.titles.borrow_mut().insert(native_id.clone(), opening.clone());
        let title = opening.await.inspect_err(|_| self.forget_title(&native_id))?;
        let session = OmpTitleSession { adapter: self, native_id, title };
        if session.adapter.0.destroyed.get() {
            session.dispose().await?;
            return Err(destroyed_error());
        }
        Ok(Rc::new(session))
    }

    fn forget_title(&self, native_id: &str) {
        let forgotten = self.0.titles.borrow_mut().shift_remove(native_id);
        drop(forgotten);
    }

    /// Ends every title process. One still starting has seen `retiring` and ends itself.
    pub(super) fn end_titles(&self) -> Vec<Promise<()>> {
        let titles: Vec<_> = self.0.titles.borrow().values().cloned().collect();
        let end = |opening: Promise<OmpTitleProcess>| {
            Promise::start(async move {
                match opening.await {
                    Ok(title) => title.dispose().await,
                    Err(_) => Ok(()),
                }
            })
        };
        titles.into_iter().map(end).collect()
    }
}

struct OmpTitleSession {
    adapter: OmpRpcAdapter,
    native_id: String,
    title: OmpTitleProcess,
}

#[async_trait(?Send)]
impl SideSession for OmpTitleSession {
    fn native_id(&self) -> &str {
        &self.native_id
    }

    /// Only the text is sent. Attachments, App tools and turn instructions have no place in this process.
    async fn send(&self, input: SideMessage) -> Res<AdapterResponse> {
        let signal = AbortSignal::any([input.abort_signal, self.adapter.0.retiring.signal()]);
        let answer = self.title.ask(&input.text, signal).await?;
        Ok(AdapterResponse { text: answer.text, usage: answer.usage, ..AdapterResponse::default() })
    }

    async fn dispose(&self) -> Res {
        let _ = self.title.dispose().await;
        self.adapter.forget_title(&self.native_id);
        Ok(())
    }
}
