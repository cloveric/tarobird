//! Creates or finds a session and gives it the permissions and the model the
//! Bot's settings ask for.
use std::future::Future;
use std::pin::Pin;

use tb_config::deepseek_config_source::DeepSeekConfigSource;
use tb_config::deepseek_models::{decode_deep_seek_model, encode_deep_seek_model};
use tb_config::instance_config::{ReadOptions, read_validated_config_file, resolve_engine_override};
use tb_engine_api::{Engine, EngineOverride, ExternalSession};
use tb_js::json::ValueExt;
use tb_js::string::trim;
use tb_js::{AbortSignal, JsError, Promise, Res, Value, bail, json, obj, path, time};
use tb_protocol::approval_mode::{ApprovalMode, DEFAULT_APPROVAL_MODE, normalize_approval_mode};

use super::parse::{NOTHING, SessionRow, abort_error, is_legacy_command_attachment_schema_error, rpc_details, some_text};
use super::{Adapter, resolved};
use crate::deepseek_harness_protocol::RPC_ERROR;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeepSeekHarnessPermissionPreset {
    ReadOnly,
    WorkspaceWrite,
    FullAuto,
    DangerFullAccess,
}

impl DeepSeekHarnessPermissionPreset {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "read-only",
            Self::WorkspaceWrite => "workspace-write",
            Self::FullAuto => "full-auto",
            Self::DangerFullAccess => "danger-full-access",
        }
    }

    pub fn for_approval_mode(mode: ApprovalMode) -> Self {
        match mode {
            ApprovalMode::Bypass => Self::DangerFullAccess,
            ApprovalMode::FullAuto => Self::FullAuto,
            ApprovalMode::Normal => Self::WorkspaceWrite,
        }
    }
}

/// The model and the effort of the settings.
type Configured = (Option<String>, Option<String>);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeepSeekHarnessModelSelection {
    pub provider: Option<String>,
    pub model: Option<String>,
    pub reasoning_effort: Option<String>,
}

impl DeepSeekHarnessModelSelection {
    /// What the harness reports, when it names a provider and a model.
    pub(super) fn read(value: Option<&Value>) -> Option<Self> {
        let value = value?;
        Some(Self {
            provider: Some(some_text(value, "provider")?),
            model: Some(some_text(value, "model")?),
            reasoning_effort: value.str_prop("reasoningEffort").map(trim).filter(|effort| !effort.is_empty()).map(str::to_owned),
        })
    }

    /// The model as the settings name it.
    fn configured(&self) -> Res<Configured> {
        let model = self.model.as_deref().filter(|model| !model.is_empty());
        let provider = self.provider.as_deref().filter(|provider| !provider.is_empty());
        let model = match (provider, model) {
            (Some(provider), Some(model)) => Some(encode_deep_seek_model(provider, model)?),
            (None, model) => model.map(str::to_owned),
            _ => None,
        };
        Ok((model, self.reasoning_effort.clone()))
    }
}

/// `deepSeekModelSelection(model, effort)` of the settings.
pub fn deep_seek_model_selection(configured_model: Option<&str>, reasoning_effort: Option<&str>) -> Res<Option<DeepSeekHarnessModelSelection>> {
    let text = |value: Option<&str>| value.map(trim).filter(|value| !value.is_empty()).map(str::to_owned);
    let (model, reasoning_effort) = (text(configured_model), text(reasoning_effort));
    let Some(model) = model else {
        return Ok(reasoning_effort.map(|effort| DeepSeekHarnessModelSelection { reasoning_effort: Some(effort), ..Default::default() }));
    };
    if let Some((provider, model_id)) = decode_deep_seek_model(&model) {
        return Ok(Some(DeepSeekHarnessModelSelection { provider: Some(provider), model: Some(model_id), reasoning_effort }));
    }
    if model.starts_with("dsh-model:") {
        bail!("DeepSeek Harness model_id_invalid");
    }
    Ok(Some(DeepSeekHarnessModelSelection { provider: None, model: Some(model), reasoning_effort }))
}

fn resolve_model_selection(
    current: &DeepSeekHarnessModelSelection,
    baseline: Option<&DeepSeekHarnessModelSelection>,
    configured: Option<&DeepSeekHarnessModelSelection>,
    groups: &[Value],
) -> Res<DeepSeekHarnessModelSelection> {
    let base = baseline.unwrap_or(current);
    let configured_model = configured.and_then(|configured| configured.model.as_deref());
    let Some(model) = configured_model.or(base.model.as_deref()).filter(|model| !model.is_empty()) else {
        bail!("DeepSeek Harness has no model to configure");
    };
    // A stored full identity never falls back to another provider. Legacy bare
    // IDs are accepted only when the current native inventory is unambiguous.
    let requested_provider = match (configured, configured_model) {
        (Some(configured), Some(_)) => configured.provider.as_deref(),
        _ => base.provider.as_deref(),
    };
    let requested_provider = requested_provider.filter(|provider| !provider.is_empty());
    let mut matches = groups
        .iter()
        .filter_map(|group| Some((group.str_prop("id")?, group.arr_prop("models")?)))
        .flat_map(|(provider, models)| models.iter().filter(|candidate| candidate.str_prop("id") == Some(model)).map(move |metadata| (provider, metadata)));
    let mut matches = matches.by_ref().filter(|(provider, _)| requested_provider.is_none_or(|requested| requested == *provider));
    let (Some((provider, metadata)), None) = (matches.next(), matches.next()) else { bail!("DeepSeek Harness model_unavailable") };
    let reasoning = metadata.prop("reasoning");
    let efforts = reasoning.and_then(|reasoning| reasoning.arr_prop("efforts"));
    if reasoning.is_some() && efforts.is_none() {
        bail!("DeepSeek Harness model_catalog_unavailable");
    }
    let asked = configured.and_then(|configured| configured.reasoning_effort.clone());
    let reasoning_effort = asked.or_else(|| {
        let follows_base = configured.is_none_or(|configured| configured.model.is_none() && configured.provider.is_none());
        if follows_base { base.reasoning_effort.clone() } else { reasoning.and_then(|reasoning| reasoning.str_prop("defaultEffort")).map(str::to_owned) }
    });
    if let Some(effort) = &reasoning_effort
        && !efforts.into_iter().flatten().any(|item| item.str_prop("id") == Some(effort))
    {
        bail!("DeepSeek Harness effort_incompatible");
    }
    Ok(DeepSeekHarnessModelSelection {
        provider: Some(provider.to_owned()),
        model: Some(model.to_owned()),
        reasoning_effort: reasoning_effort.filter(|effort| !effort.is_empty()),
    })
}

pub(super) struct RuntimeConfiguration {
    permission_preset: DeepSeekHarnessPermissionPreset,
    pub(super) model: Option<DeepSeekHarnessModelSelection>,
    enforce_default_model: bool,
}

impl RuntimeConfiguration {
    fn fingerprint(&self) -> String {
        format!("{:?}", (self.permission_preset, &self.model, self.enforce_default_model))
    }
}

impl Adapter {
    /// Harness rejects writer handoffs before enqueueing a prompt or running a
    /// command. Retry only that explicit, same-session refusal; never replay an
    /// uncertain receipt.
    pub(super) async fn request_with_writer_recovery(
        &self,
        session_id: &str,
        method: &'static str,
        payload: Value,
        signal: Option<&AbortSignal>,
    ) -> Res<Value> {
        let prompts = method == "session.prompt";
        let mut delays = [250, 500, 1_000, 2_000].into_iter();
        loop {
            self.assert_usable()?;
            tb_js::abort::check(signal)?;
            // Prompt admission stays observable after Stop, including a late
            // acceptance. Only the wait after a known refusal is interruptible.
            let error = match self.gateway().request(method, payload.clone(), signal.filter(|_| !prompts)).await {
                Ok(answer) => return Ok(answer),
                Err(error) => error,
            };
            let refused = error.is(RPC_ERROR)
                && error.has_code("session/writer-held")
                && rpc_details(&error).and_then(|details| details.str_prop("sessionId")) == Some(session_id);
            let Some(delay) = delays.next().filter(|_| refused) else { return Err(error) };
            // Keep the typed refusal on prompt cancellation so the cancellation
            // knows that a missing receipt is confirmed non-admission.
            let stopped = || if prompts { error.clone() } else { abort_error() };
            let Some(signal) = signal else {
                time::sleep(delay).await;
                continue;
            };
            if signal.is_aborted() {
                return Err(stopped());
            }
            tokio::select! {
                biased;
                _ = signal.cancelled() => return Err(stopped()),
                () = time::sleep(delay) => {}
            }
        }
    }

    pub(super) async fn create_or_attach_session(&self, session_id: &str, workspace: &str, signal: Option<&AbortSignal>) -> Res {
        let requested = resolved(workspace);
        let known = self.known_workspaces.borrow().get(session_id).cloned();
        if let Some(known) = known {
            if known != requested {
                bail!("DeepSeek Harness session {session_id} belongs to {known}, not {requested}");
            }
            if self.detached_sessions.borrow().contains(session_id) {
                self.gateway().request("session.resume", json!({ "sessionId": session_id, "cwd": requested }), signal).await?;
                self.detached_sessions.borrow_mut().remove(session_id);
            }
            return Ok(());
        }
        let payload = json!({ "sessionId": session_id, "cwd": requested, "agentPreset": "standard" });
        let response = self.request_with_writer_recovery(session_id, "session.create", payload, signal).await?;
        let Some(actual) = some_text(&response, "sessionId") else {
            bail!("DeepSeek Harness session.create returned no sessionId");
        };
        if actual != session_id {
            bail!("DeepSeek Harness changed preallocated session id {session_id} to {actual}");
        }
        self.known_workspaces.borrow_mut().insert(session_id.to_owned(), requested);
        Ok(())
    }

    /// Returns the model the harness confirmed, if one was asked for.
    pub(super) async fn configure_session(
        &self,
        session_id: &str,
        signal: Option<&AbortSignal>,
        requested: Option<&EngineOverride>,
    ) -> Res<Option<DeepSeekHarnessModelSelection>> {
        let mut confirmed = None;
        // Model selection is per Harness session; the fingerprint re-selects when an override changes.
        let runtime = self.load_runtime_configuration(requested).await?;
        let fingerprint = runtime.fingerprint();
        let is_configured = || self.configured_sessions.borrow().get(session_id) == Some(&fingerprint);
        if !is_configured() {
            let command = format!("/permission {}", runtime.permission_preset.as_str());
            self.execute_harness_command(session_id, &command, signal).await?;
        }
        if runtime.model.is_some() || runtime.enforce_default_model {
            let default = if runtime.enforce_default_model { Some(self.load_host_default_model(signal, false).await?) } else { None };
            let models = self.gateway().request("session.models", json!({ "sessionId": session_id }), signal).await?;
            let groups = models.arr_prop("groups").filter(|_| models.arr_prop("failures").is_some_and(Vec::is_empty));
            let Some(groups) = groups else { bail!("DeepSeek Harness model_catalog_unavailable") };
            let Some(current) = DeepSeekHarnessModelSelection::read(models.prop("current")) else {
                bail!("DeepSeek Harness session.models returned no current provider/model");
            };
            let target = resolve_model_selection(&current, default.as_ref(), runtime.model.as_ref(), groups)?;
            // Remote follow projections can lag the selectModel acknowledgement.
            // A changed override must be applied even if that old view equals it.
            if !is_configured() || current != target {
                let selection = obj! {
                    "sessionId": session_id, "provider": target.provider.as_deref(), "model": target.model.as_deref(),
                    "reasoningEffort" ?: target.reasoning_effort.as_deref(),
                };
                let acknowledgement = self.gateway().request("session.selectModel", selection, signal).await?;
                if DeepSeekHarnessModelSelection::read(acknowledgement.prop("selected")).as_ref() != Some(&target) {
                    bail!("DeepSeek Harness selection_unconfirmed");
                }
            }
            confirmed = Some(target);
        }
        self.configured_sessions.borrow_mut().insert(session_id.to_owned(), fingerprint);
        Ok(confirmed)
    }

    pub(super) async fn execute_harness_command(&self, session_id: &str, line: &str, signal: Option<&AbortSignal>) -> Res<String> {
        let execute = |attachment_field: &'static str| {
            let payload = json!({ "args": { "agentId": session_id, "line": line, attachment_field: [] } });
            // The first command after a restart is what takes over the session's writer.
            self.request_with_writer_recovery(session_id, "commands/execute", payload, signal)
        };
        let mut field = self.command_attachment_field.get().unwrap_or("submittedAttachments");
        let execution = match execute(field).await {
            Err(error) if field == "submittedAttachments" && is_legacy_command_attachment_schema_error(&error) => {
                field = "images";
                execute(field).await?
            }
            answer => answer?,
        };
        self.command_attachment_field.set(Some(field));
        if !execution.is_object() {
            bail!("DeepSeek Harness did not recognize {line}");
        }
        let result = execution.prop("result").unwrap_or(NOTHING);
        let text = result.str_prop("text").unwrap_or_default();
        match result.str_prop("kind") {
            Some("success") => Ok(text.to_owned()),
            Some("error") if !text.is_empty() => Err(JsError::new(text)),
            Some("error") => bail!("DeepSeek Harness command {line} failed"),
            _ => bail!("DeepSeek Harness returned an invalid result for {line}"),
        }
    }

    pub(super) async fn load_runtime_configuration(&self, requested: Option<&EngineOverride>) -> Res<RuntimeConfiguration> {
        let own = || self.options.model.as_ref().map_or_else(|| Ok(Configured::default()), DeepSeekHarnessModelSelection::configured);
        let Some(config_path) = self.options.config_path.as_deref().filter(|path| !path.is_empty()) else {
            let asked = requested.filter(|requested| requested.effort.is_some() || requested.model.as_ref().is_some_and(|model| !model.is_empty()));
            let model = match asked {
                Some(asked) => {
                    let (model, effort) = resolve_engine_override(Engine::Deepseek, own()?, Some(asked))?;
                    deep_seek_model_selection(model.as_deref(), effort.as_deref())?
                }
                None => self.options.model.clone(),
            };
            return Ok(RuntimeConfiguration { permission_preset: self.options.permission_preset, model, enforce_default_model: false });
        };
        let config = read_validated_config_file(config_path, ReadOptions::execution()).await?;
        let approval_mode = normalize_approval_mode(config.get("approvalMode")).unwrap_or(DEFAULT_APPROVAL_MODE);
        // A saved source takes effect on restart. A draining adapter still owns the
        // old profile and must not apply preferences from the newly saved source.
        let configured = if DeepSeekConfigSource::from_config(config.get("deepseekConfigSource")).unwrap_or_default() == self.options.source {
            let text = |key| config.get(key).and_then(Value::as_str).map(str::to_owned);
            (text("model"), text("effort"))
        } else {
            own()?
        };
        let (model, effort) = resolve_engine_override(Engine::Deepseek, configured, requested)?;
        Ok(RuntimeConfiguration {
            permission_preset: DeepSeekHarnessPermissionPreset::for_approval_mode(approval_mode),
            model: deep_seek_model_selection(model.as_deref(), effort.as_deref())?,
            enforce_default_model: true,
        })
    }

    /// One read serves every session that waits for it.
    pub(super) fn load_host_default_model<'a>(
        &'a self,
        signal: Option<&'a AbortSignal>,
        retried: bool,
    ) -> Pin<Box<dyn Future<Output = Res<DeepSeekHarnessModelSelection>> + 'a>> {
        Box::pin(async move {
            if let Some(known) = self.host_default_model.borrow().clone() {
                return Ok(known);
            }
            let shared = self.host_default_model_read.borrow().clone();
            let read = shared.unwrap_or_else(|| {
                let (this, signal) = (self.strong(), signal.cloned());
                let read = Promise::start(async move { this.read_host_default_model(signal.as_ref()).await });
                self.host_default_model_read.replace(Some(read.clone()));
                read
            });
            match read.clone().await {
                Ok(model) => {
                    self.host_default_model.replace(Some(model.clone()));
                    Ok(model)
                }
                Err(error) => {
                    let current = self.host_default_model_read.borrow().as_ref().is_some_and(|current| current.same(&read));
                    if current {
                        drop(self.host_default_model_read.take());
                    }
                    // The shared read carries the signal of the session that began it. Stopped there, it is read
                    // once more for a session that was not stopped.
                    if !retried && !tb_engine_api::is_aborted(signal) && error.name() == "AbortError" {
                        return self.load_host_default_model(signal, true).await;
                    }
                    Err(error)
                }
            }
        })
    }

    async fn read_host_default_model(&self, signal: Option<&AbortSignal>) -> Res<DeepSeekHarnessModelSelection> {
        let settings = self.gateway().request("settings.describe", json!({}), signal).await?;
        let from_settings = settings
            .arr_prop("namespaces")
            .into_iter()
            .flatten()
            .filter(|namespace| namespace.str_prop("ns") == Some("agent-default-model"))
            .find_map(|namespace| DeepSeekHarnessModelSelection::read(namespace.prop("value")));
        if let Some(selection) = from_settings {
            return Ok(selection);
        }
        let host = self.gateway().request("host.describe", json!({}), signal).await?;
        DeepSeekHarnessModelSelection::read(Some(&host)).ok_or_else(|| JsError::new("DeepSeek Harness did not expose its default provider/model"))
    }

    pub(super) async fn list_session_rows(&self, signal: Option<&AbortSignal>) -> Res<Vec<SessionRow>> {
        let response = self.gateway().request("session.list", json!({}), signal).await?;
        Ok(response.arr_prop("items").into_iter().flatten().filter_map(SessionRow::of).collect())
    }

    pub(super) async fn validate_external_session(&self, session_id: &str, workspace_override: Option<&str>) -> Res<ExternalSession> {
        let _operation = self.use_harness();
        self.ensure_operational(None).await?;
        let Some(row) = self.list_session_rows(None).await?.into_iter().find(|row| row.session_id == session_id) else {
            bail!("DeepSeek Harness session {session_id} is not present in session.list");
        };
        let Some(info) = external_session(row) else {
            bail!("DeepSeek Harness session {session_id} has no verifiable workspace");
        };
        if let Some(workspace) = workspace_override.filter(|workspace| !workspace.is_empty())
            && resolved(workspace) != resolved(&info.cwd)
        {
            bail!("DeepSeek Harness session {session_id} belongs to {}, not {workspace}", info.cwd);
        }
        self.known_workspaces.borrow_mut().insert(session_id.to_owned(), resolved(&info.cwd));
        Ok(info)
    }

    pub(super) async fn list_external_sessions(&self, cwd: Option<&str>, limit: Option<usize>) -> Res<Vec<ExternalSession>> {
        let _operation = self.use_harness();
        self.ensure_operational(None).await?;
        let expected = cwd.filter(|cwd| !cwd.is_empty()).map(resolved);
        let rows = self.list_session_rows(None).await?;
        let belongs = |info: &ExternalSession| expected.as_ref().is_none_or(|expected| path::resolve(&[&info.cwd]) == *expected);
        Ok(rows.into_iter().filter(|row| !row.blank).filter_map(external_session).filter(belongs).take(limit.unwrap_or(50)).collect())
    }
}

/// `None` for a session without a workspace that could be checked.
fn external_session(row: SessionRow) -> Option<ExternalSession> {
    Some(ExternalSession { session_id: row.session_id, cwd: row.cwd?, title: row.title, updated_at: Some(time::iso(row.updated_at as i64)) })
}
