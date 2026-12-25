//! The adapter's part of `deepseek_title`. A title is one call of the
//! harness's own `llm` service, made inside the harness this Bot already uses:
//! no session is created, read into the model or written, and no tool is
//! listed.
use std::cell::Cell;
use std::rc::Rc;

use async_trait::async_trait;
use tb_engine_api::errors::with_failed_turn_usage;
use tb_engine_api::{AdapterResponse, OpenTitleInput, SideMessage, SideSession};
use tb_js::{AbortController, AbortSignal, JsError, Promise, Res, bail, hash};

use super::{Adapter, DeepSeekHarnessModelSelection};
use crate::deepseek_title::{DeepSeekTitleReply, DeepSeekTitleRequest, DeepSeekTitleRoute};

struct DeepSeekTitleSession {
    native_id: String,
    adapter: Rc<Adapter>,
    source_session_id: String,
    route: Option<DeepSeekTitleRoute>,
    closed: AbortController,
    asked: Cell<bool>,
}

fn route_of(model: DeepSeekHarnessModelSelection) -> Option<DeepSeekTitleRoute> {
    let present = |text: Option<String>| text.filter(|text| !text.is_empty());
    Some(DeepSeekTitleRoute { provider: present(model.provider)?, model: present(model.model)? })
}

impl Adapter {
    pub(super) fn title_capability(&self) -> bool {
        self.gateway().writes_titles()
    }

    pub(super) async fn open_title_session(&self, input: OpenTitleInput) -> Res<Rc<dyn SideSession>> {
        if !self.title_capability() {
            bail!("unsupported");
        }
        let signal = AbortSignal::any(input.abort_signal.into_iter().chain([self.retiring.signal()]));
        let _operation = self.use_harness();
        self.ensure_operational(Some(&signal)).await?;
        // The harness prefers the model its log names for this conversation. This one
        // serves a conversation that has not been loaded since the harness started.
        let configured = self.load_runtime_configuration(None).await?.model.unwrap_or_default();
        let route = if configured.model.as_deref().is_some_and(|model| !model.is_empty()) {
            route_of(configured)
        } else {
            route_of(self.load_host_default_model(Some(&signal), false).await?)
        };
        signal.throw_if_aborted()?;
        Ok(Rc::new(DeepSeekTitleSession {
            native_id: format!("deepseek-title-{}", hash::uuid()),
            adapter: self.strong(),
            source_session_id: input.source_session_id,
            route,
            closed: AbortController::new(),
            asked: Cell::new(false),
        }))
    }
}

#[async_trait(?Send)]
impl SideSession for DeepSeekTitleSession {
    fn native_id(&self) -> &str {
        &self.native_id
    }

    /// Only the text is sent. Attachments, App tools and turn instructions
    /// have no place in this call.
    async fn send(&self, input: SideMessage) -> Res<AdapterResponse> {
        if self.closed.signal().is_aborted() || self.asked.replace(true) {
            bail!("failed");
        }
        let adapter = self.adapter.clone();
        let request = DeepSeekTitleRequest { session_id: self.source_session_id.clone(), text: input.text, route: self.route.clone() };
        let signal = AbortSignal::any([input.abort_signal, self.closed.signal(), adapter.retiring.signal()]);
        let reply = Promise::start(async move {
            let _call = adapter.use_harness();
            adapter.gateway().write_title(request, &signal).await
        });
        match reply.await? {
            DeepSeekTitleReply::Written { text, usage } => Ok(AdapterResponse { text, usage, ..AdapterResponse::default() }),
            DeepSeekTitleReply::Unsupported => bail!("unsupported"),
            DeepSeekTitleReply::Failed { usage } => Err(with_failed_turn_usage(JsError::new("failed"), usage.as_ref())),
        }
    }

    async fn dispose(&self) -> Res {
        self.closed.abort();
        Ok(())
    }
}
