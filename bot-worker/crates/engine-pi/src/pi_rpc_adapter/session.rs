//! What the adapter knows and says about a session: state, subscribers, and
//! the move of a process to another session.
use std::rc::Rc;

use tb_js::json::ValueExt;
use tb_js::promise::spawn_quiet;
use tb_js::{JsError, Res, Value, fs, path};

use super::state::{PiState, Worker};
use super::{Adapter, IMPORT_MAX_BYTES, command, is_thinking_level, same_workspace, thinking_levels};
use crate::pi_native_types::{PiModelSource, PiNativeEvent, PiNativeModel, PiNativeModelScope, PiNativeProjectTrust, PiNativeState};
use crate::pi_rpc_client::PiRequestOptions;
use crate::pi_rpc_protocol::{PiModelRef, is_pi_placeholder_model};
use crate::pi_session_store::{PiSessionHeader, has_pi_trust_gated_files, is_safe_pi_session_id};
use tb_config::pi_models::decode_pi_model;

pub(super) struct ImportCandidate {
    pub path: String,
    pub header: PiSessionHeader,
    pub same_workspace: bool,
    pub already_present: bool,
}

impl Adapter {
    /// Pi's state as it answered. `worker.state` took it in stream order (`on_response`), and later events may have moved it on.
    pub(super) async fn refresh_state(&self, worker: &Worker) -> Res<PiState> {
        let state = worker.client.request(command("get_state"), PiRequestOptions::default()).await?;
        Ok(PiState::read(&state))
    }

    /// Make the Host's view follow Pi's. An extension command can replace the
    /// session on its own (`ctx.newSession`, `ctx.fork`, `ctx.switchSession`);
    /// the process then serves a different native session than the one it is
    /// filed under here. Returns the session id the process serves now.
    pub(super) async fn reconcile_session(self: &Rc<Self>, worker: &Rc<Worker>) -> Res<String> {
        if !worker.is_live() {
            return Ok(worker.session_id());
        }
        let state = self.refresh_state(worker).await?;
        if worker.serves(&state.session_id) { Ok(state.session_id) } else { self.adopt_replacement(worker, "native", Some(state)).await }
    }

    /// The same process now serves another native session. File it under the new
    /// id, move the subscribers, and tell them. A session opened from a file
    /// outside the Bot's own directory is remembered by path so it can be found
    /// again. If another process already serves that session it is closed: one
    /// session file must not have two writers.
    pub(super) async fn adopt_replacement(self: &Rc<Self>, worker: &Rc<Worker>, reason: &'static str, known: Option<PiState>) -> Res<String> {
        let previous = worker.session_id();
        let state = match known {
            Some(state) => state,
            None => self.refresh_state(worker).await?,
        };
        let next = state.session_id;
        if next == previous {
            return Ok(previous);
        }
        if !is_safe_pi_session_id(&next) {
            // An id the Host cannot address later: do not file the process under it.
            self.close_worker(worker, 2_000).await;
            return Err(JsError::new("Pi switched to a session the Host cannot address"));
        }
        if let Some(other) = self.workers.get(&next).filter(|other| !Rc::ptr_eq(other, worker)) {
            if other.turn().is_some() || other.exclusive.get().is_some() {
                self.close_worker(worker, 2_000).await;
                return Err(JsError::new("Pi switched to a session that is busy in another conversation"));
            }
            self.close_worker(&other, 2_000).await;
        }
        if self.workers.get(&previous).is_some_and(|current| Rc::ptr_eq(&current, worker)) {
            self.workers.remove(&previous);
        }
        worker.move_to(&next);
        self.workers.set(&next, worker.clone());
        if matches!(reason, "fork" | "clone") {
            self.store.inherit_record(&previous, &next).await?;
        }
        if let Some(file) = state.session_file {
            let file = path::resolve(&[&file]);
            if path::dirname(&file) != self.store.session_dir() {
                self.store.update_record(&next, vec![("externalPath", Some(file.into()))]).await?;
            }
        }
        for (session_id, ..) in self.subscribers.borrow_mut().iter_mut().filter(|(session_id, ..)| *session_id == previous) {
            *session_id = next.clone();
        }
        self.publish(&next, &PiNativeEvent::SessionReplaced { previous_session_id: previous, session_id: next.clone(), reason });
        self.publish_state(worker);
        Ok(next)
    }

    pub(super) fn publish(&self, session_id: &str, event: &PiNativeEvent) {
        let listeners: Vec<_> = self.subscribers.borrow().iter().filter(|(known, ..)| known == session_id).map(|(.., listener)| listener.clone()).collect();
        for listener in listeners {
            listener(event);
        }
    }

    pub(super) fn publish_state(self: &Rc<Self>, worker: &Rc<Worker>) {
        if self.subscribers.borrow().iter().all(|(known, ..)| !worker.serves(known)) {
            return;
        }
        let (adapter, worker) = (self.clone(), worker.clone());
        spawn_quiet(async move {
            let state = adapter.describe_state(&worker).await?;
            adapter.publish(&worker.session_id(), &PiNativeEvent::State(Box::new(state)));
            Ok(())
        });
    }

    pub(super) async fn describe_state(&self, worker: &Worker) -> Res<PiNativeState> {
        let state = worker.state.borrow().clone();
        let record = self.store.record(&worker.session_id()).await?;
        let level = state.thinking_level.clone().unwrap_or_default();
        let levels = match worker.client.request(command("get_available_thinking_levels"), PiRequestOptions::default()).await {
            Ok(reply) => thinking_levels(&reply).into_iter().filter(|level| is_thinking_level(level)).collect(),
            // Keep the current level.
            Err(_) => vec![level.clone()],
        };
        let model = state.model.filter(|model| !is_pi_placeholder_model(Some(model))).map(|model| {
            let text = |key: &str| model.str_prop(key).unwrap_or_default().to_owned();
            PiNativeModel {
                provider: text("provider"),
                model_id: text("id"),
                name: text("name"),
                reasoning: model.prop("reasoning").is_some_and(ValueExt::truthy),
                input: model.arr_prop("input").into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect(),
                context_window: model.f64_prop("contextWindow").unwrap_or(0.0),
            }
        });
        let pending = worker.queue.borrow().clone();
        let ui = worker.ui.borrow().clone();
        Ok(PiNativeState {
            session_id: worker.session_id(),
            session_name: state.session_name,
            model,
            model_source: record.text("modelSource").and_then(PiModelSource::from_name).unwrap_or(PiModelSource::Native),
            thinking_level: level,
            available_thinking_levels: levels,
            is_streaming: state.is_streaming,
            is_compacting: state.is_compacting,
            steering_mode: state.steering_mode,
            follow_up_mode: state.follow_up_mode,
            auto_compaction_enabled: state.auto_compaction_enabled,
            pending,
            bridge: if worker.open_bridge().is_some() { "connected" } else { "unavailable" },
            ui,
        })
    }

    pub(super) async fn describe_trust(&self, worker: &Worker) -> Res<PiNativeProjectTrust> {
        let decision = self.store.trust_decision(&worker.cwd).await?;
        Ok(PiNativeProjectTrust { has_project_files: has_pi_trust_gated_files(&worker.cwd).await, decision, loaded: worker.trusted.get() })
    }

    pub(super) async fn describe_scope(&self, worker: &Worker) -> Res<PiNativeModelScope> {
        let scope = self.store.scoped_models().await?;
        let scope = scope.iter().filter_map(|model| decode_pi_model(model)).map(|(provider, model)| PiModelRef::new(provider, model)).collect();
        let mut native_patterns = Vec::new();
        if let Some(bridge) = worker.open_bridge()
            && let Ok(settings) = bridge.read_settings().await
        {
            let enabled = settings.get("enabledModels").and_then(Value::as_array);
            native_patterns = enabled.into_iter().flatten().filter_map(Value::as_str).take(200).map(str::to_owned).collect();
        }
        Ok(PiNativeModelScope { scope, native_patterns })
    }

    /// A local file offered for import: a regular file of bounded size whose first line is a Pi session header.
    pub(super) async fn import_candidate(&self, worker: &Worker, file: &str) -> Res<Option<ImportCandidate>> {
        // "~/…" as the owner would type it in a terminal; anything relative is taken from the workspace.
        let expanded =
            if file == "~" || file.starts_with("~/") || file.starts_with("~\\") { path::join(&[&path::home(), &file[1..]]) } else { file.to_owned() };
        let resolved = path::resolve(&[&worker.cwd, &expanded]);
        // A symbolic link could point anywhere; the owner names the real file.
        let Ok(info) = fs::lstat(&resolved).await else { return Ok(None) };
        if !info.is_file || info.size == 0 || info.size > IMPORT_MAX_BYTES {
            return Ok(None);
        }
        let Some(header) = self.store.read_header(&resolved).await.filter(|header| is_safe_pi_session_id(&header.id)) else { return Ok(None) };
        let existing = self.store.find(&header.id, Some(&worker.cwd)).await?;
        Ok(Some(ImportCandidate {
            path: resolved,
            same_workspace: same_workspace(&header.cwd, &worker.cwd),
            already_present: existing.is_some() || self.workers.get(&header.id).is_some(),
            header,
        }))
    }
}
