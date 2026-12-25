//! A handle on the process that serves a session right now.
use std::rc::Rc;

use async_trait::async_trait;
use tb_engine_api::{IsCurrentSession, PiLiveSession};
use tb_js::json::ValueExt;
use tb_js::time::now_ms;
use tb_js::{JsError, Res, Value};

use super::choices::Choice;
use super::settings::Authorize;
use super::state::Worker;
use super::{Adapter, command, detached};
use crate::pi_bridge_extension::PI_BRIDGE_COMMAND;
use crate::pi_native_types::{PiNativeCommand, pi_native_rejected};
use crate::pi_rpc_client::PiRequestOptions;
use crate::pi_rpc_protocol::PiModelRef;

#[derive(Clone)]
struct LiveSession(Rc<Live>);

struct Live {
    adapter: Rc<Adapter>,
    worker: Rc<Worker>,
    token: String,
    generation: u64,
    session_id: String,
}

fn stale() -> JsError {
    pi_native_rejected("The Pi session this control was opened for is no longer current; nothing was changed", "not-found", None)
}

impl Live {
    fn is_current(&self) -> bool {
        let Self { adapter, worker, token, generation, session_id } = self;
        !adapter.destroyed.get()
            && worker.is_live()
            && worker.has_token(token)
            && worker.generation() == *generation
            && worker.serves(session_id)
            && adapter.workers.get(session_id).is_some_and(|current| Rc::ptr_eq(&current, worker))
    }

    fn guard(&self) -> Res {
        if self.is_current() { Ok(()) } else { Err(stale()) }
    }

    async fn read<T>(&self, work: impl Future<Output = Res<T>>) -> Res<T> {
        self.guard()?;
        let value = work.await?;
        self.guard()?;
        Ok(value)
    }
}

impl LiveSession {
    /// Goes on when the caller stops waiting: a change may already be on its way to Pi.
    async fn write(&self, choice: Choice, is_current: IsCurrentSession) -> Res<Value> {
        let live = self.0.clone();
        detached(async move {
            let change = async {
                // A change is use of the worker, so the idle sweep does not close it mid-change. Reads do not count:
                // a client that keeps looking must not keep an idle process alive.
                live.worker.last_used_at.set(now_ms());
                // Checked on both sides of the caller's own asynchronous check, right before each native write.
                let checked = live.clone();
                let authorize: Authorize = Rc::new(move || {
                    let (live, is_current) = (checked.clone(), is_current.clone());
                    Box::pin(async move {
                        live.guard()?;
                        if !is_current().await? {
                            return Err(stale());
                        }
                        live.guard()
                    })
                });
                live.adapter.choose_for_session(&live.worker, choice, Some(authorize)).await?;
                live.guard()?;
                Ok(live.adapter.describe_state(&live.worker).await?.to_value())
            };
            live.read(change).await
        })
        .await
    }
}

#[async_trait(?Send)]
impl PiLiveSession for LiveSession {
    fn token(&self) -> &str {
        &self.0.token
    }

    fn is_current(&self) -> bool {
        self.0.is_current()
    }

    async fn get_state(&self) -> Res<Value> {
        let live = &self.0;
        live.read(async {
            live.adapter.refresh_state(&live.worker).await?;
            live.guard()?;
            Ok(live.adapter.describe_state(&live.worker).await?.to_value())
        })
        .await
    }

    async fn list_models(&self) -> Res<Vec<Value>> {
        self.0.read(self.0.adapter.native_models(&self.0.worker)).await
    }

    /// The extension, prompt-template and skill commands of this very process and session generation.
    /// Asked of this worker only: a handle never starts, restarts or substitutes a process.
    async fn list_commands(&self) -> Res<Vec<Value>> {
        let commands = self.0.read(self.0.adapter.native_commands(&self.0.worker)).await?;
        Ok(commands.iter().map(PiNativeCommand::to_value).collect())
    }

    async fn set_model(&self, model: Option<(String, String)>, is_current: IsCurrentSession) -> Res<Value> {
        self.write(Choice::Model(model.map(|(provider, model)| PiModelRef::new(provider, model))), is_current).await
    }

    async fn set_thinking_level(&self, level: Option<&str>, is_current: IsCurrentSession) -> Res<Value> {
        self.write(Choice::Thinking(level.filter(|level| !level.is_empty()).map(str::to_owned)), is_current).await
    }
}

impl Adapter {
    pub(super) fn live_session(self: &Rc<Self>, session_id: &str) -> Option<Rc<dyn PiLiveSession>> {
        let worker = self.workers.get(session_id).filter(|worker| !self.destroyed.get() && worker.is_live())?;
        let (token, generation) = (worker.token(), worker.generation());
        Some(Rc::new(LiveSession(Rc::new(Live { adapter: self.clone(), worker, token, generation, session_id: session_id.to_owned() }))))
    }

    pub(super) async fn native_models(&self, worker: &Worker) -> Res<Vec<Value>> {
        let reply = worker.client.request(command("get_available_models"), PiRequestOptions::default()).await?;
        Ok(reply.arr_prop("models").cloned().unwrap_or_default())
    }

    /// Pi's own `get_commands` for this process. Names are Pi's invocation names (a duplicate gets `name:2`, runner.ts:839-849).
    pub(super) async fn native_commands(&self, worker: &Worker) -> Res<Vec<PiNativeCommand>> {
        let reply = worker.client.request(command("get_commands"), PiRequestOptions::default()).await?;
        let known = reply.arr_prop("commands").into_iter().flatten().filter_map(|command| {
            let text = |key: &str| command.str_prop(key).filter(|text| !text.is_empty()).map(str::to_owned);
            let (name, source) = (command.str_prop("name")?, command.str_prop("source")?);
            (name != PI_BRIDGE_COMMAND && matches!(source, "extension" | "prompt" | "skill")).then(|| PiNativeCommand {
                name: name.to_owned(),
                source: source.to_owned(),
                description: text("description"),
                scope: command.prop("sourceInfo").and_then(|info| info.str_prop("scope")).filter(|scope| !scope.is_empty()).map(str::to_owned),
            })
        });
        Ok(known.collect())
    }
}
