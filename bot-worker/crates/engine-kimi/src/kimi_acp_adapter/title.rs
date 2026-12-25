//! A title is one prompt to an agent without tools, in a Kimi home made for
//! it. The conversation's session is not opened, so its idle process keeps
//! running and a running turn is not disturbed. See `kimi_title`.
use std::rc::Rc;

use async_trait::async_trait;
use tb_config::kimi_models::read_kimi_configures_hooks;
use tb_engine_api::{AdapterResponse, OpenTitleInput, SideMessage, SideSession};
use tb_engine_kit::Platform;
use tb_engine_kit::command_invocation::build_command_invocation;
use tb_js::{AbortSignal, Promise, Res, bail, hash};

use super::Adapter;
use crate::kimi_title::{KimiTitleHome, KimiTitleLaunch, KimiTitleOptions, open_kimi_title, probe_kimi_title_version};

pub async fn open_title_session(adapter: &Rc<Adapter>, input: OpenTitleInput) -> Res<Rc<dyn SideSession>> {
    if adapter.destroyed.get() {
        bail!("expired");
    }
    let Some(home) = adapter.engine_home_path.clone().filter(|home| !home.is_empty()) else { bail!("unsupported") };
    let signal = AbortSignal::any(input.abort_signal.into_iter().chain([adapter.history_lifetime.signal()]));
    let executable = adapter.kimi_executable.clone();
    let launch = KimiTitleLaunch {
        invocation: Rc::new(move |args| build_command_invocation(&executable, args, Platform::current())),
        env: adapter.child_env.clone(),
        spawn_fn: adapter.spawn_kimi.clone(),
        kill_process_tree_fn: adapter.kill_process_tree.clone(),
    };
    // Kimi has no switch for the owner's `[[hooks]]`: their commands would run for the title
    // too and be handed its text. Refuse instead of running them.
    match read_kimi_configures_hooks(&adapter.child_env, Some(&home)).await {
        Some(false) => {}
        Some(true) => bail!("unsupported"),
        None => bail!("failed"),
    }
    let version = adapter.title_version(&launch).await?;
    if !version {
        bail!("{}", if adapter.destroyed.get() { "expired" } else { "unsupported" });
    }
    signal.throw_if_aborted()?;
    let live = adapter.find_worker_for_hook(&input.source_session_id).and_then(|worker| worker.model.clone());
    let model = match live {
        Some(model) => Some(model),
        None => adapter.load_runtime_options(None).await?.model,
    };
    let opening = open_kimi_title(KimiTitleOptions { launch, home, model, signal: Some(signal), temporary_root: None });
    let native_id = format!("kimi-title-{}", hash::uuid());
    adapter.titles.set(&native_id, opening.clone());
    let title = opening.await.inspect_err(|_| drop(adapter.titles.delete(&native_id)))?;
    let session = KimiTitleSession { adapter: adapter.clone(), native_id, title };
    if adapter.destroyed.get() {
        session.dispose().await?;
        bail!("expired");
    }
    Ok(Rc::new(session))
}

impl Adapter {
    async fn title_version(self: &Rc<Self>, launch: &KimiTitleLaunch) -> Res<bool> {
        if self.destroyed.get() {
            return Ok(false);
        }
        let probe = self.title_version.get().unwrap_or_else(|| {
            let (launch, lifetime) = (launch.clone(), self.history_lifetime.signal());
            Promise::start(async move { Ok(probe_kimi_title_version(&launch, lifetime).await) })
        });
        self.title_version.set(Some(probe.clone()));
        let is_supported = probe.await?;
        // An updated Kimi is noticed: only a version that qualifies is remembered.
        if !is_supported {
            self.title_version.set(None);
        }
        Ok(is_supported)
    }

    /// Ends every title process and removes its home. What is still starting has seen `history_lifetime` and ends itself.
    pub(super) async fn end_titles(&self) {
        if let Some(probe) = self.title_version.get() {
            let _ = probe.await;
        }
        let end = |opening: Promise<KimiTitleHome>| Promise::start(async move { opening.await?.dispose().await });
        let ending: Vec<_> = self.titles.values().into_iter().map(end).collect();
        for ended in ending {
            let _ = ended.await;
        }
    }
}

struct KimiTitleSession {
    adapter: Rc<Adapter>,
    native_id: String,
    title: KimiTitleHome,
}

#[async_trait(?Send)]
impl SideSession for KimiTitleSession {
    fn native_id(&self) -> &str {
        &self.native_id
    }

    /// Only the text is sent. Attachments, App tools and turn instructions have no place in this home.
    async fn send(&self, input: SideMessage) -> Res<AdapterResponse> {
        let signal = AbortSignal::any([input.abort_signal, self.adapter.history_lifetime.signal()]);
        let answer = self.title.ask(&input.text, signal).await?;
        Ok(AdapterResponse { text: answer.text, usage: answer.usage, ..AdapterResponse::default() })
    }

    async fn dispose(&self) -> Res {
        let disposed = self.title.dispose().await;
        self.adapter.titles.delete(&self.native_id);
        disposed
    }
}
