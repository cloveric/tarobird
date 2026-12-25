//! Model, thinking level and approval gate: what the Bot sets by default and
//! how a change is written to Pi.
use std::rc::Rc;

use tb_config::instance_config::{ReadOptions, read_validated_config_file, resolve_engine_override};
use tb_engine_api::{Engine, EngineOverride};
use tb_js::json::{Value, ValueExt};
use tb_js::promise::LocalFuture;
use tb_js::string::trim;
use tb_js::{JsError, Promise, Res, bail, obj};
use tb_protocol::approval_mode::{ApprovalMode, DEFAULT_APPROVAL_MODE, normalize_approval_mode};

use super::events::{UiSource, warning};
use super::state::Worker;
use super::{Adapter, command, is_thinking_level, model_label, thinking_levels};
use crate::pi_native_types::{PI_NATIVE_REJECTED, PI_NATIVE_UNCERTAIN, PiModelSource, pi_native_rejected, pi_native_uncertain};
use crate::pi_rpc_client::{PI_RPC_COMMAND, PiCatalogQuery, PiRequestOptions, query_pi_catalog};
use crate::pi_rpc_protocol::{PiModelRef, same_pi_model};
use crate::pi_session_store::{PiRecordPatch, pi_bot_default_fingerprint};
use tb_config::pi_models::{PI_THINKING_LEVELS, decode_pi_model, pi_thinking_levels};

/// `{ gate, botModel, botEffort, ticket }`
pub(super) struct Runtime {
    pub gate: bool,
    pub bot_model: Option<String>,
    pub bot_effort: Option<String>,
    /// Model and effort of a dispatcher override.
    pub ticket: Option<(Option<String>, Option<String>)>,
}

/// The requester's own check.
pub(super) type Authorize = Rc<dyn Fn() -> LocalFuture<'static, Res>>;

/// One change to one process, for the session it was started for.
#[derive(Clone)]
pub(super) struct SettingsScope(Rc<Scope>);

struct Scope {
    adapter: Rc<Adapter>,
    worker: Rc<Worker>,
    token: String,
    session_id: String,
    authorize: Option<Authorize>,
}

fn is_rejected(error: &JsError, reason: &str) -> bool {
    error.is(PI_NATIVE_REJECTED) && error.get_str("reason").as_deref() == Some(reason)
}

impl SettingsScope {
    pub fn session_id(&self) -> &str {
        &self.0.session_id
    }

    /// `worker.state` is what Pi last reported. Between Pi moving to another session and the Host filing
    /// the process under it, that is the only sign of the move.
    fn same(&self) -> bool {
        let Scope { adapter, worker, token, session_id, .. } = &*self.0;
        !adapter.destroyed.get()
            && !worker.closed.get()
            && worker.has_token(token)
            && worker.serves(session_id)
            && worker.state.borrow().session_id == *session_id
            && adapter.workers.get(session_id).is_some_and(|current| Rc::ptr_eq(&current, worker))
    }

    /// Must pass immediately before each native write.
    pub async fn check(&self) -> Res {
        let replaced = || {
            let text = "The Pi session was replaced while its model settings were being changed; the change was not completed or recorded";
            Err(pi_native_rejected(text, "not-found", None))
        };
        if !self.same() {
            return replaced();
        }
        let Some(authorize) = &self.0.authorize else { return Ok(()) };
        authorize().await?;
        if self.same() { Ok(()) } else { replaced() }
    }

    /// The only way the bookkeeping of a change is written.
    pub async fn record(&self, patch: PiRecordPatch) -> Res {
        // Refused at this point, a native write may already be in place: say only what is known.
        let not_recorded = || {
            let text = "The Pi session or the request stopped being current while its model settings were being changed; the change was not recorded";
            pi_native_rejected(text, "not-found", None)
        };
        let store = &self.0.adapter.store;
        // Have the state file in memory first, so that only the checks stand between the native write and the record.
        store.record(self.session_id()).await?;
        if let Err(error) = self.check().await {
            return Err(if is_rejected(&error, "not-found") { not_recorded() } else { error });
        }
        // Asked once more at the moment the record changes: the store may still have waited.
        if store.update_record_if(self.session_id(), patch, || self.same()).await? { Ok(()) } else { Err(not_recorded()) }
    }
}

/// What `restore_native_default` does about the thinking level.
#[derive(Default)]
pub(super) struct Restore<'a> {
    pub thinking: bool,
    pub required_thinking: Option<&'a str>,
}

impl Adapter {
    pub(super) async fn load_runtime(&self, requested: Option<&EngineOverride>) -> Res<Runtime> {
        let (mut bot_model, mut bot_effort, mut approval_mode) = (None, None, DEFAULT_APPROVAL_MODE);
        if let Some(config_path) = self.options.config_path.as_deref().filter(|path| !path.is_empty()) {
            let parsed = read_validated_config_file(config_path, ReadOptions::execution()).await?;
            let text = |key: &str| parsed.get(key).and_then(Value::as_str).map(trim).filter(|text| !text.is_empty()).map(str::to_owned);
            approval_mode = normalize_approval_mode(parsed.get("approvalMode")).unwrap_or(DEFAULT_APPROVAL_MODE);
            bot_model = text("model");
            bot_effort = text("effort");
        }
        let asked = requested.filter(|requested| requested.model.as_ref().is_some_and(|model| !model.is_empty()) || requested.effort.is_some());
        let ticket = match asked {
            Some(asked) => {
                let (model, effort) = resolve_engine_override(Engine::Pi, (bot_model.clone(), bot_effort.clone()), Some(asked))?;
                Some((model.filter(|model| !model.is_empty()), effort))
            }
            None => None,
        };
        Ok(Runtime { gate: approval_mode != ApprovalMode::Bypass, bot_model, bot_effort, ticket })
    }

    pub(super) async fn apply_gate(&self, worker: &Worker, gate: bool) -> Res {
        let bridge = worker.open_bridge();
        if gate && bridge.is_none() {
            bail!(
                "Pi tool approval is unavailable for this session (the TaroBird bridge did not connect), so the turn was not started. Start a new conversation or restart the Bot to connect it again. Full access also starts the turn, but then Pi runs every tool without asking."
            );
        }
        if worker.gate.get() == Some(gate) {
            return Ok(());
        }
        if let Some(bridge) = bridge {
            bridge.set_gate(gate).await?;
        }
        worker.gate.set(Some(gate));
        Ok(())
    }

    /// The Bot-wide model and effort are a default, not a per-turn force: they are
    /// applied when a session first runs and again only when that individual Bot
    /// field changes. A choice in the other field made in the conversation survives.
    /// Clearing the Bot setting undoes exactly what it had imposed and nothing
    /// the conversation chose itself. A dispatcher ticket override is applied on
    /// every turn of its session.
    pub(super) async fn apply_model_settings(self: &Rc<Self>, worker: &Rc<Worker>, runtime: &Runtime, scope: &SettingsScope) -> Res {
        if let Some((model, effort)) = &runtime.ticket {
            if let Some(model) = model {
                self.set_model_exact(worker, &decode_model(model)?, scope).await?;
            }
            if let Some(effort) = effort {
                self.set_thinking_exact(worker, effort, scope).await?;
            }
            return scope.record(vec![("modelSource", Some(PiModelSource::Ticket.as_str().into()))]).await;
        }
        let (bot_model, bot_effort) = (runtime.bot_model.as_deref(), runtime.bot_effort.as_deref());
        let fingerprint = pi_bot_default_fingerprint(bot_model, bot_effort);
        let record = self.store.record(scope.session_id()).await?;
        let model_fingerprint = pi_bot_default_fingerprint(bot_model, None);
        let thinking_fingerprint = pi_bot_default_fingerprint(None, bot_effort);
        // Older records know only the pair. If unchanged, migrate without writing to Pi;
        // otherwise retain the old apply-both behavior once, since neither previous value is known.
        let legacy_unchanged = record.text("appliedBotDefault") == Some(fingerprint.as_str());
        let (applied_model, applied_thinking) = (record.text("appliedBotModelDefault"), record.text("appliedBotThinkingDefault"));
        let model_changed = applied_model.map_or(!legacy_unchanged, |applied| applied != model_fingerprint);
        let thinking_changed = applied_thinking.map_or(!legacy_unchanged, |applied| applied != thinking_fingerprint);
        let mut patch: PiRecordPatch = vec![
            ("appliedBotDefault", Some(fingerprint.into())),
            ("appliedBotModelDefault", Some(model_fingerprint.into())),
            ("appliedBotThinkingDefault", Some(thinking_fingerprint.into())),
        ];
        if !model_changed && !thinking_changed {
            if applied_model.is_none() || applied_thinking.is_none() {
                scope.record(patch).await?;
            }
            return Ok(());
        }
        let level_now = || worker.state.borrow().thinking_level.clone();
        let model_now = || worker.state.borrow().model_ref();
        let imposed_by_bot = record.text("modelSource") == Some(PiModelSource::BotDefault.as_str());
        let imposed_model = record.bot_default_model().filter(|_| imposed_by_bot);
        let still_imposed_model = imposed_model.is_some() && same_pi_model(model_now().as_ref(), imposed_model.as_ref());
        let imposed_thinking = record.text("botDefaultThinking").filter(|level| !level.is_empty());
        let still_imposed_thinking = imposed_thinking.is_some() && level_now().as_deref() == imposed_thinking;
        // Ownership must survive Pi resetting thinking during an uncertain model
        // write. A conversation's explicit thinking choice clears this record.
        let retained_thinking =
            bot_effort.filter(|effort| model_changed && !thinking_changed && imposed_thinking == Some(*effort) && (bot_model.is_some() || imposed_by_bot));
        let thinking_before = if still_imposed_thinking { record.text("thinkingBeforeBotDefault").map(str::to_owned) } else { level_now() };
        let (model_before, level_before) = (model_now(), level_now());
        let mut model_restored = false;

        if let (true, Some(bot_model)) = (model_changed, bot_model) {
            let reference = decode_model(bot_model)?;
            if let Some(effort) = retained_thinking {
                self.validate_thinking_for_model(worker, &reference, effort).await?;
            }
            self.set_model_exact(worker, &reference, scope).await?;
            patch.push(("modelSource", Some(PiModelSource::BotDefault.as_str().into())));
            patch.push(("botDefaultModel", Some(reference.to_value())));
        } else if model_changed && still_imposed_model {
            // The Bot default was cleared and this session still runs the model it had imposed: return to Pi's own default.
            let options = Restore { thinking: thinking_changed && still_imposed_thinking, required_thinking: retained_thinking };
            model_restored = self.restore_native_default(worker, scope, options).await?;
            patch.push(("modelSource", Some(PiModelSource::Native.as_str().into())));
            patch.push(("botDefaultModel", None));
            if !model_restored {
                let text = "Pi's default model is not available right now; the conversation keeps its current model.";
                self.publish_ui(worker, warning(text.to_owned()), UiSource::Host);
            }
        } else if model_changed && imposed_by_bot {
            patch.push(("modelSource", Some(PiModelSource::Session.as_str().into())));
            patch.push(("botDefaultModel", None));
        }

        // Pi's set_model applies its per-model/default thinking setting. Reapply an
        // unchanged Bot-owned effort even if an earlier uncertain write already
        // selected the target model. No intermediate checkpoint or retry flag needed.
        if let Some(effort) = retained_thinking {
            self.set_thinking_exact(worker, effort, scope).await?;
        } else if model_changed
            && !thinking_changed
            && !same_pi_model(model_before.as_ref(), model_now().as_ref())
            && level_before != level_now()
            && let Some(level) = level_before.as_deref().filter(|level| is_thinking_level(level))
        {
            if self.available_levels(worker).await?.iter().any(|known| known == level) {
                self.set_thinking_exact(worker, level, scope).await?;
            } else {
                let now = level_now().unwrap_or_else(|| "its default".to_owned());
                let text = format!("The new Pi model does not support the conversation's {level} thinking level; Pi selected {now}.");
                self.publish_ui(worker, warning(text), UiSource::Host);
            }
        }

        if let (true, Some(effort)) = (thinking_changed, bot_effort) {
            self.set_thinking_exact(worker, effort, scope).await?;
            patch.push(("botDefaultThinking", Some(effort.into())));
            patch.push(("thinkingBeforeBotDefault", thinking_before.map(Value::from)));
        } else if thinking_changed {
            // The Bot effort was cleared. If the session still runs the level it had imposed, put back what was there before;
            // a model that was just returned to Pi's default already carries Pi's own level.
            if let Some(level) = thinking_before.as_deref().filter(|level| !level.is_empty())
                && still_imposed_thinking
                && !model_restored
                && level_now().as_deref() != Some(level)
            {
                let levels = self.available_levels(worker).await?;
                if is_thinking_level(level) && levels.iter().any(|known| known == level) {
                    self.write_thinking(worker, level, scope).await?;
                    self.refresh_state(worker).await?;
                    self.publish_state(worker);
                }
            }
            patch.push(("botDefaultThinking", None));
            patch.push(("thinkingBeforeBotDefault", None));
        }
        scope.record(patch).await
    }

    pub(super) async fn available_levels(&self, worker: &Worker) -> Res<Vec<String>> {
        Ok(thinking_levels(&*worker.client.request(command("get_available_thinking_levels"), PiRequestOptions::default()).await?))
    }

    /// The scope is asked immediately before each native write; refusing there leaves Pi untouched.
    pub(super) async fn set_model_exact(self: &Rc<Self>, worker: &Rc<Worker>, reference: &PiModelRef, scope: &SettingsScope) -> Res {
        if same_pi_model(worker.state.borrow().model_ref().as_ref(), Some(reference)) {
            return Ok(());
        }
        let command = obj! { "type": "set_model", "provider": reference.provider.as_str(), "modelId": reference.model_id.as_str() };
        match self.settings_write(worker, "set_model", command, scope).await {
            Ok(model) => {
                worker.state.borrow_mut().model = Some((*model).clone()).filter(|model| !model.is_null());
                if let Err(error) = self.refresh_state(worker).await {
                    worker.settings_uncertain.set(true);
                    return Err(pi_native_uncertain("set_model", Some(error)));
                }
                self.publish_state(worker);
                Ok(())
            }
            Err(error) if error.is(PI_RPC_COMMAND) && error.get_str("kind").as_deref() == Some("model-unavailable") => {
                // Pi words an unknown model and a provider without credentials identically.
                let label = model_label(reference);
                let text =
                    format!("Invalid model selection: {label} is not available in Pi. Either the model does not exist or its provider is not signed in.");
                Err(pi_native_rejected(text, "model-unavailable", None))
            }
            Err(error) => Err(error),
        }
    }

    /// Reject an incompatible retained Bot effort before changing the model.
    async fn validate_thinking_for_model(&self, worker: &Worker, reference: &PiModelRef, level: &str) -> Res {
        let reply = worker.client.request(command("get_available_models"), PiRequestOptions::default()).await?;
        let wanted = |model: &&Value| model.str_prop("provider") == Some(&reference.provider) && model.str_prop("id") == Some(&reference.model_id);
        // Keep Pi's own unavailable-model error and credential check.
        let Some(model) = reply.arr_prop("models").into_iter().flatten().find(wanted) else { return Ok(()) };
        let levels = pi_thinking_levels(model);
        if levels.contains(&level) {
            return Ok(());
        }
        let text = format!("Invalid model selection: {} has no \"{level}\" effort (available: {})", model_label(reference), levels.join(", "));
        Err(pi_native_rejected(text, "thinking-unsupported", Some(levels.into_iter().map(str::to_owned).collect())))
    }

    pub(super) async fn set_thinking_exact(self: &Rc<Self>, worker: &Rc<Worker>, level: &str, scope: &SettingsScope) -> Res {
        if !is_thinking_level(level) {
            let allowed = PI_THINKING_LEVELS.map(str::to_owned).to_vec();
            return Err(pi_native_rejected(format!("Invalid model selection: \"{level}\" is not a Pi thinking level"), "thinking-unsupported", Some(allowed)));
        }
        if worker.state.borrow().thinking_level.as_deref() == Some(level) {
            return Ok(());
        }
        let levels = self.available_levels(worker).await?;
        if !levels.iter().any(|known| known == level) {
            // Pi would clamp silently and report success.
            let model = worker.state.borrow().model_ref().map_or_else(|| "the current model".to_owned(), |reference| model_label(&reference));
            let text = format!("Invalid model selection: {model} has no \"{level}\" effort (available: {})", levels.join(", "));
            return Err(pi_native_rejected(text, "thinking-unsupported", Some(levels)));
        }
        self.write_thinking(worker, level, scope).await?;
        self.refresh_state(worker).await?;
        self.publish_state(worker);
        Ok(())
    }

    pub(super) async fn write_thinking(&self, worker: &Worker, level: &str, scope: &SettingsScope) -> Res {
        self.settings_write(worker, "set_thinking_level", obj! { "type": "set_thinking_level", "level": level }, scope).await.map(drop)
    }

    /// The only place a model or thinking level is written to Pi. Pi handles
    /// commands concurrently and answers `set_model` only after checking the
    /// provider's credentials, so a write that ran out of time is not cancelled:
    /// it can still land, after and over a later one. Such a process is marked
    /// uncertain and receives no further writes.
    async fn settings_write(&self, worker: &Worker, kind: &'static str, command: Value, scope: &SettingsScope) -> Res<Rc<Value>> {
        if worker.settings_uncertain.get() {
            return Err(pi_native_uncertain(kind, None));
        }
        scope.check().await?;
        if worker.settings_uncertain.get() {
            return Err(pi_native_uncertain(kind, None));
        }
        let options = PiRequestOptions { timeout_ms: self.options.settings_write_timeout_ms.filter(|limit| *limit > 0), ..PiRequestOptions::default() };
        match worker.client.request(command, options).await {
            // Pi said no: nothing was changed. Anything else (deadline, lost pipe) leaves the outcome open.
            Err(error) if !error.is(PI_RPC_COMMAND) => {
                worker.settings_uncertain.set(true);
                Err(pi_native_uncertain(kind, Some(error)))
            }
            answer => answer,
        }
    }

    /// Run one complete model or thinking change (its lookups, native writes and
    /// bookkeeping) with no other such change to the same process in between.
    /// After the wait the process must still be the one asked about.
    /// `explicit`: a choice someone made; it is refused outright on an uncertain
    /// process. Applying defaults at a turn start is refused only if it would
    /// have to write.
    ///
    /// A native write waits on Pi, and the process can be serving another session
    /// by the time Pi answers. So the session a change was started for is fixed
    /// here and never read from the worker again: `scope.check` must pass before
    /// each native write, and `scope.record` is the only way its bookkeeping is
    /// written. `authorize` is the requester's own check; it is asked again at
    /// each of those points.
    pub(super) fn settings_task(
        self: &Rc<Self>,
        worker: &Rc<Worker>,
        session_id: &str,
        explicit: bool,
        authorize: Option<Authorize>,
        run: impl FnOnce(SettingsScope) -> LocalFuture<'static, Res> + 'static,
    ) -> Promise<()> {
        let (adapter, session_id) = (self.clone(), session_id.to_owned());
        let scope = SettingsScope(Rc::new(Scope { adapter, worker: worker.clone(), token: worker.token(), session_id, authorize }));
        worker.settings_queue.push(async move {
            if !scope.same() {
                return Err(pi_native_rejected("The Pi session changed while this was waiting; nothing was changed", "not-found", None));
            }
            if explicit && scope.0.worker.settings_uncertain.get() {
                return Err(pi_native_uncertain("the change", None));
            }
            run(scope).await
        })
    }

    pub(super) async fn restore_native_default(self: &Rc<Self>, worker: &Rc<Worker>, scope: &SettingsScope, options: Restore<'_>) -> Res<bool> {
        match self.take_native_default(worker, scope, options).await {
            // A failed precondition and an unconfirmed write must reach the caller as what they are;
            // anything else means the default could not be restored.
            Err(error) if error.is(PI_NATIVE_UNCERTAIN) || is_rejected(&error, "not-found") || is_rejected(&error, "thinking-unsupported") => Err(error),
            Err(_) => Ok(false),
            restored => restored,
        }
    }

    async fn take_native_default(self: &Rc<Self>, worker: &Rc<Worker>, scope: &SettingsScope, options: Restore<'_>) -> Res<bool> {
        let query = PiCatalogQuery {
            // Reading the default must not start the owner's MCP servers. Extensions stay on: they can register providers.
            extra_args: vec!["--no-mcp".to_owned()],
            spawn_fn: self.options.spawn_fn.clone(),
            kill_process_tree_fn: self.options.kill_process_tree_fn.clone(),
            ..PiCatalogQuery::new(self.options.launch.clone(), worker.cwd.clone(), self.options.child_env.clone())
        };
        let catalog = match &self.options.query_catalog_fn {
            Some(ask) => ask(query).await,
            None => query_pi_catalog(query).await,
        };
        let Some(current) = catalog?.current else { return Ok(false) };
        let reference = PiModelRef::new(current.provider, current.model_id);
        if let Some(level) = options.required_thinking.filter(|level| !level.is_empty()) {
            self.validate_thinking_for_model(worker, &reference, level).await?;
        }
        self.set_model_exact(worker, &reference, scope).await?;
        if let Some(level) = Some(current.thinking_level.as_str()).filter(|level| options.thinking && is_thinking_level(level))
            && worker.state.borrow().thinking_level.as_deref() != Some(level)
            && self.available_levels(worker).await?.iter().any(|known| known == level)
        {
            self.write_thinking(worker, level, scope).await?;
            self.refresh_state(worker).await?;
        }
        Ok(true)
    }
}

pub(super) fn decode_model(value: &str) -> Res<PiModelRef> {
    match decode_pi_model(value) {
        Some((provider, model)) => Ok(PiModelRef::new(provider, model)),
        None => bail!("Invalid model selection: \"{value}\" is not a Pi provider/model reference"),
    }
}
