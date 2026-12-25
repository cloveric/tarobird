//! A user message: from admission to the finished turn.
use std::cell::{Cell, RefCell};

use tb_engine_api::{AdapterResponse, AppPlatformTools, Engine, EngineStreamEvent, EventSink, UserMessageInput};
use tb_engine_kit::abort_race::race_abort;
use tb_engine_kit::turn_instructions::{combine_instructions, prepend_private_turn_instructions};
use tb_js::string::trim;
use tb_js::{JsError, Promise, Res, bail};

use super::CodexAppServerAdapter;
use super::errors;
use super::process::{PreInputHooks, RuntimeOptions};
use super::readers::{ModelSettings, codex_turn_settings, load_instructions};
use super::threads::WhenGone;
use super::turns::{SettingChange, TurnStart};
use crate::no_text;
use tb_config::custom_catalog_max::is_custom_codex_max;
use tb_config::instance_config::unsupported_engine_effort_error;

const DELIVERY_AFTER_WAKE: &str = "When a delegated task produces files the user requested, the parent can send them to the original chat with app_send_file or app_send_batch when it wakes. Check the receipt and do not republish confirmed attachments. If the engine cannot wake the parent, collect the result before finishing.";
const WRITER_LOCK_LEAKED: &str = "Recycling Codex app-server after its own writer lock leaked";

/// The threads one send holds; released when dropped.
struct Reservations {
    adapter: CodexAppServerAdapter,
    keys: RefCell<Vec<String>>,
}

impl Reservations {
    fn reserve(&self, key: &str) -> Res {
        if self.keys.borrow().iter().any(|held| held == key) {
            return Ok(());
        }
        if self.adapter.active_turn_entries.borrow().contains(key) || self.adapter.pending_turns.borrow().contains_key(key) {
            bail!("Codex thread {key} already has an in-flight turn");
        }
        self.adapter.active_turn_entries.borrow_mut().insert(key.to_owned());
        self.keys.borrow_mut().push(key.to_owned());
        Ok(())
    }

    fn release(&self) {
        for key in std::mem::take(&mut *self.keys.borrow_mut()) {
            self.adapter.active_turn_entries.borrow_mut().remove(&key);
        }
        self.adapter.notify_idle_waiters_if_idle();
    }
}

impl Drop for Reservations {
    fn drop(&mut self) {
        self.release();
    }
}

/// One message on its way into Codex.
struct Sending {
    adapter: CodexAppServerAdapter,
    input: UserMessageInput,
    options: RuntimeOptions,
    /// What this message asks for besides the Bot's own settings.
    turn_settings: ModelSettings,
    hooks: PreInputHooks,
    persona: Option<String>,
    cwd: String,
    input_committed: Cell<bool>,
}

fn build_prompt(input: &UserMessageInput, turn_instructions: Option<&str>, instructions: Option<&str>) -> String {
    let mut parts = Vec::new();
    if let Some(instructions) = instructions.filter(|instructions| !instructions.is_empty()) {
        parts.push(format!("[System Instructions]\n{instructions}\n[End Instructions]"));
    }
    parts.push(prepend_private_turn_instructions(&input.text, turn_instructions));
    parts.extend(input.files.iter().map(|file| format!("Attachment: {file}")));
    parts.join("\n")
}

/// Emits the `session` event the bridge binds on. Awaited (best effort) so the
/// thread id is persisted before anything else can fail the turn.
fn emit_session_event(thread_id: &str, sink: Option<EventSink>) -> Promise<()> {
    let session_id = Some(thread_id.to_owned());
    Promise::start(async move {
        if let Some(sink) = sink {
            // Session binding is best effort; it must never fail the turn.
            let _ = sink(EngineStreamEvent::Session { session_id }).await;
        }
        Ok(())
    })
}

impl CodexAppServerAdapter {
    pub(super) async fn send(&self, session_id: &str, input: UserMessageInput) -> Res<AdapterResponse> {
        let options = self.load_runtime_options(input.committed_config.as_ref()).await?;
        let turn_settings = codex_turn_settings((options.model.clone(), options.effort.clone()), input.engine_override.as_ref())?;
        if let Some(captured) = &input.on_turn_config_captured {
            captured();
        }
        let mut sending = Sending {
            adapter: self.clone(),
            hooks: PreInputHooks::of(&input),
            cwd: input.workspace_override.clone().unwrap_or_else(|| self.cwd.clone()),
            input,
            options,
            turn_settings,
            persona: None,
            input_committed: Cell::new(false),
        };
        sending.ensure_initialized().await?;
        if let Some(path) = &self.instructions_path {
            sending.persona = load_instructions(path).await;
        }
        sending.hooks.assert_before_input_commit()?;
        sending.run(session_id).await
    }
}

impl Sending {
    fn hooks(&self) -> Option<&PreInputHooks> {
        (!self.input_committed.get()).then_some(&self.hooks)
    }

    fn assert_before_input_commit(&self) -> Res {
        self.hooks().map_or(Ok(()), PreInputHooks::assert_before_input_commit)
    }

    async fn ensure_initialized(&self) -> Res {
        self.assert_before_input_commit()?;
        let before_child_spawn = self.hooks().and_then(|hooks| hooks.before_child_spawn.clone());
        let started = self.adapter.ensure_initialized(&self.options, before_child_spawn).await;
        if let (Err(error), Some(hooks)) = (&started, self.hooks()) {
            hooks.startup_failed(error)?;
        }
        started
    }

    async fn run(&self, session_id: &str) -> Res<AdapterResponse> {
        let adapter = &self.adapter;
        let mut writer_recovery_attempted = false;
        loop {
            let reservations = Reservations { adapter: adapter.clone(), keys: RefCell::default() };
            reservations.reserve(session_id)?;
            let error = match self.attempt(session_id, &reservations).await {
                Ok(response) => return Ok(response),
                Err(error) => error,
            };
            if let Some(conflict) = errors::writer_conflict(&error).filter(|conflict| !writer_recovery_attempted && conflict.is_own_child) {
                writer_recovery_attempted = true;
                reservations.release();
                if conflict.child_generation != adapter.child_generation.get() {
                    self.ensure_initialized().await?;
                    continue;
                }
                if adapter.is_idle() {
                    drop(adapter.shut_down(Some(conflict.child_generation), Some(WRITER_LOCK_LEAKED)));
                    self.ensure_initialized().await?;
                    continue;
                }
                adapter.defer_child_recycle(conflict.child_generation, WRITER_LOCK_LEAKED);
            }
            let is_aborted = self.input.abort_signal.as_ref().is_some_and(tb_js::AbortSignal::is_aborted);
            if let Some(hooks) = self.hooks().filter(|_| !is_aborted) {
                hooks.startup_failed(&error)?;
            }
            return Err(error);
        }
    }

    async fn attempt(&self, session_id: &str, reservations: &Reservations) -> Res<AdapterResponse> {
        let (adapter, input) = (&self.adapter, &self.input);
        let supplied_tools = input.app_platform_tools.as_ref();
        // Start the user's turn directly. A separate compact turn cannot
        // receive turn/steer and would race the CLI's own context management.
        let thread_id =
            adapter.resolve_thread_for_message_with_retry(session_id, &self.options, &self.cwd, supplied_tools, WhenGone::Start, self.hooks()).await?;
        reservations.reserve(&thread_id)?;
        self.assert_before_input_commit()?;
        // Announce the thread BEFORE the turn can fail. Every other adapter emits a
        // mid-turn `session` event that Bridge.handleAuthorizedTurn binds on; the
        // app-server adapter only reported its thread id through a SUCCESSFUL
        // response, so a /stop or a timeout on the first turn of an unbound chat
        // (new chat, or after /reset) discarded the new thread id and the next
        // message silently started over.
        // Mirrors the process adapter.
        let announce_thread = || async {
            let announce = || emit_session_event(&thread_id, input.on_engine_event.clone());
            let Some(signal) = &input.abort_signal else { return announce().await };
            race_abort(announce, signal, || ()).await?;
            if signal.is_aborted() {
                bail!("Codex app-server turn aborted");
            }
            Ok(())
        };
        // Codex has no history for a new thread until its first input. If this
        // turn stops or is deferred before that, the chat must not stay bound to
        // a thread that a later Codex process cannot find. Such a thread is
        // announced with its input below.
        let unused_thread = adapter.unused_threads.borrow().contains(&thread_id);
        if !unused_thread {
            announce_thread().await?;
        }
        let app_tools = self.tools_for(&thread_id).await?;
        let app_instructions = supplied_tools.and_then(|_| {
            combine_instructions(self.persona.as_deref(), app_tools.as_ref().map(|tools| tools.instructions.as_str()).or(input.instructions.as_deref()))
        });
        // App context is a protocol field, not a synthetic user message. This
        // keeps platform/persona prose out of the first-message session title.
        let prompt = if supplied_tools.is_some() {
            build_prompt(input, None, None)
        } else {
            let instructions = combine_instructions(self.persona.as_deref(), input.instructions.as_deref());
            build_prompt(input, input.turn_instructions.as_deref(), instructions.as_deref())
        };
        let (settings, model_change, effort_change) = self.effective_settings(&thread_id).await?;
        self.wait_for_artifact_wakes(&thread_id).await?;
        self.assert_before_input_commit()?;
        self.input_committed.set(true);
        if let Some(committed) = &input.on_engine_input_committed {
            committed();
        }
        if unused_thread {
            announce_thread().await?;
        }
        let app_context = supplied_tools.map(|_| {
            let turn_instructions = app_tools.as_ref().map_or(input.turn_instructions.as_deref(), |tools| tools.turn_instructions.as_deref());
            let delivers_later = app_tools.as_ref().is_some_and(|tools| tools.codex_background_artifacts.is_some());
            let parts = [app_instructions.as_deref(), turn_instructions, delivers_later.then_some(DELIVERY_AFTER_WAKE)];
            parts.into_iter().flatten().filter(|part| !part.is_empty()).collect::<Vec<_>>().join("\n\n")
        });
        let start = TurnStart {
            prompt,
            on_progress: input.on_progress.clone(),
            on_engine_event: input.on_engine_event.clone(),
            on_approval_request: input.on_approval_request.clone(),
            abort_signal: input.abort_signal.clone(),
            timeout_ms: (!input.disable_runtime_timeout).then_some(adapter.turn_timeout_ms),
            app_platform_tools: app_tools,
            app_context,
            settings,
            execution_context: supplied_tools.and_then(|tools| tools.execution_instructions.clone()),
            effort_first: self.turn_settings.0.is_none() && self.turn_settings.1.is_some(),
            effort_change,
            model_change,
            extra_workspaces: input.extra_workspaces.clone(),
            ..TurnStart::default()
        };
        // A config change may be deferred while the shared child is busy. Gate
        // approvals with the mode that actually spawned the running child, not
        // the newly-read config, so policy and sandbox never become half-applied.
        let turn = adapter.start_turn(&thread_id, adapter.current_approval_mode.get(), start).await?;
        let text = trim(&turn.text);
        Ok(AdapterResponse {
            text: if text.is_empty() { no_text(input.locale) } else { text.to_owned() },
            session_id: Some(thread_id).filter(|thread_id| thread_id != session_id),
            usage: turn.usage,
            ..AdapterResponse::default()
        })
    }

    /// The App tools this very thread was registered with.
    async fn tools_for(&self, thread_id: &str) -> Res<Option<AppPlatformTools>> {
        let Some(supplied) = &self.input.app_platform_tools else { return Ok(None) };
        let registered = match &supplied.for_session {
            Some(for_session) => for_session(thread_id.to_owned()).await?,
            None => (supplied.is_registered)(thread_id.to_owned()).await?.then(|| supplied.clone()),
        };
        Ok(registered.map(|registered| AppPlatformTools {
            codex_background_artifacts: supplied.codex_background_artifacts.clone().or(registered.codex_background_artifacts.clone()),
            ..registered
        }))
    }

    /// turn/start keeps `model` and `effort` for the thread's later turns. This
    /// is what the turn has to send so that it runs with the settings that hold
    /// for it, and what that means for the thread.
    async fn effective_settings(&self, thread_id: &str) -> Res<(ModelSettings, Option<SettingChange>, Option<SettingChange>)> {
        let adapter = &self.adapter;
        let set = |value: &Option<String>| value.clone().filter(|value| !value.is_empty());
        let (wanted_model, wanted_effort) = (set(&self.turn_settings.0), set(&self.turn_settings.1));
        let (mut model, mut effort) = self.turn_settings.clone();
        let mut model_change = wanted_model.as_ref().map(|_| SettingChange::Override);
        let mut effort_change = wanted_effort.as_ref().map(|_| SettingChange::Override);
        let change = |restores: bool| Some(if restores { SettingChange::Restore } else { SettingChange::Override });
        let current = || adapter.current_settings();

        if wanted_model.is_none() {
            let baseline = adapter.thread_baseline_model.borrow().get(thread_id).cloned();
            let is_overridden = || adapter.thread_overridden_model.borrow().contains(thread_id);
            if let Some(own) = set(&self.options.model) {
                let runs_own = current().0.as_ref() == Some(&own);
                if is_overridden() || !runs_own || baseline.is_some_and(|baseline| baseline != own) {
                    model = Some(own);
                    model_change = change(runs_own);
                }
            } else if is_overridden() || current().0.is_some() || adapter.resumed_threads.borrow().contains(thread_id) {
                let native = adapter.resolve_native_codex_defaults(&self.cwd, None).await?.0;
                let diverges = native.is_some() && baseline.is_some() && native != baseline;
                if is_overridden() || current().0.is_some() || diverges {
                    let runs_default = set(&current().0).is_none();
                    if let Some(fallback) = native.or(baseline.filter(|_| runs_default)) {
                        model = Some(fallback);
                        model_change = change(runs_default);
                    }
                }
            }
        }

        let effective_model = model.clone().or_else(|| self.options.model.clone()).or_else(|| current().0);

        if wanted_effort.is_none() {
            let baseline = adapter.thread_baseline_effort.borrow().get(thread_id).cloned();
            let is_overridden = || adapter.thread_overridden_effort.borrow().contains(thread_id);
            if let Some(own) = set(&self.options.effort) {
                let runs_own = current().1.as_ref() == Some(&own);
                if is_overridden() || !runs_own || baseline.is_some_and(|baseline| baseline != own) {
                    effort = Some(own);
                    effort_change = change(runs_own);
                }
            } else if is_overridden() || current().1.is_some() || adapter.resumed_threads.borrow().contains(thread_id) {
                // Bot effort is set to "engine default" (`""`). Resolve Codex's true native
                // default from config.toml / model/list whenever:
                // - this thread had an explicit override,
                // - another thread kept the shared app-server busy with a stale spawn-time `-c model_reasoning_effort`, OR
                // - a resumed thread carried a persisted effort that differs from the CLI's native default (#343).
                let native = adapter.resolve_native_codex_defaults(&self.cwd, effective_model.as_deref()).await?.1;
                let diverges = native.is_some() && baseline.is_some() && native != baseline;
                if is_overridden() || current().1.is_some() || diverges {
                    let runs_default = set(&current().1).is_none();
                    if let Some(fallback) = native.or(baseline.filter(|_| runs_default)) {
                        effort = Some(fallback);
                        effort_change = change(runs_default);
                    }
                }
            }
        }
        // Only a user-selected max needs the catalog extension. Restoring
        // the CLI's own default after a temporary override still follows Codex.
        if let Some(model) = effective_model.as_deref().filter(|model| !model.is_empty() && is_custom_codex_max(Some(model), wanted_effort.as_deref()))
            && !adapter.supports_custom_max(model).await?
        {
            return Err(unsupported_engine_effort_error(Engine::Codex, "max", Some(model)));
        }
        Ok(((model, effort), model_change, effort_change))
    }

    /// turn/start can steer an already running native turn. Wait for this
    /// thread's delivery review so new user input keeps its own reply target.
    async fn wait_for_artifact_wakes(&self, thread_id: &str) -> Res {
        let adapter = &self.adapter;
        let prepared_generation = adapter.child_generation.get();
        loop {
            let settled = adapter.artifact_wakes.borrow().get(thread_id).map(|wake| wake.settled.promise());
            let Some(settled) = settled else { return Ok(()) };
            if let Some(signal) = &self.input.abort_signal {
                race_abort(|| settled, signal, || None).await?;
                signal.throw_if_aborted()?;
            } else {
                settled.await?;
            }
            if prepared_generation != adapter.child_generation.get() || !adapter.has_child() {
                return Err(JsError::new("Codex app-server closed before the new input was sent"));
            }
        }
    }
}
