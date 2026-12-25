//! `src/runtime/conversation-resume.ts`: the session and workspace a
//! conversation continues.
use std::future::Future;

use tb_engine_api::Engine;
use tb_js::fs::{is_missing, stat};
use tb_js::{JsError, Res, path};
use tb_state::session_store::{ResumeState, SessionRecord, SessionStore};

use tb_config::instance_config::{self, InstanceConfig, update_instance_config};

pub const CLAUDE_TURN_WORKSPACE_UNAVAILABLE: &str = "ClaudeTurnWorkspaceUnavailableError";

pub fn claude_turn_workspace_unavailable_error(cause: Option<JsError>) -> JsError {
    let error = JsError::class(
        &[CLAUDE_TURN_WORKSPACE_UNAVAILABLE],
        "The selected Claude workspace is unavailable. Restore access or choose a valid workspace folder.",
    );
    match cause {
        Some(cause) => error.with_cause(cause),
        None => error,
    }
}

/// `access(folder, constants.X_OK)`
#[cfg(unix)]
async fn may_enter(folder: &str) -> Res {
    let owned = folder.to_owned();
    let result = tb_js::blocking(move || {
        let name = std::ffi::CString::new(owned)?;
        // SAFETY: `name` is a valid C string for the whole call.
        match unsafe { libc::access(name.as_ptr(), libc::X_OK) } {
            0 => Ok(()),
            _ => Err(std::io::Error::last_os_error()),
        }
    });
    result.await?.map_err(|error| tb_js::fs::io_error(&error, "access", Some(std::path::Path::new(folder))))
}

/// Windows has no such permission; a folder that exists may be entered.
#[cfg(not(unix))]
async fn may_enter(_: &str) -> Res {
    Ok(())
}

async fn can_enter_workspace(workspace: &str) -> Res<bool> {
    if !stat(workspace).await?.is_dir {
        return Ok(false);
    }
    may_enter(workspace).await?;
    Ok(true)
}

async fn require_claude_turn_workspace(workspace: String) -> Res<String> {
    match can_enter_workspace(&workspace).await {
        Ok(true) => Ok(workspace),
        Ok(false) => Err(claude_turn_workspace_unavailable_error(None)),
        Err(cause) => Err(claude_turn_workspace_unavailable_error(Some(cause))),
    }
}

/// Select a workspace for one engine turn without changing its saved binding.
/// `conversation_workspace` is only asked when nothing before it decides.
pub async fn resolve_conversation_turn_workspace<F>(
    state_dir: &str,
    config: &InstanceConfig,
    conversation_workspace: impl FnOnce() -> F,
    workspace_override: Option<&str>,
) -> Res<Option<String>>
where
    F: Future<Output = Res<Option<String>>>,
{
    let saved = config.resume.as_ref().map(|resume| resume.workspace_path.as_str());
    let Some(saved) = saved.filter(|saved| config.engine == Engine::Claude && !saved.is_empty()) else {
        if let Some(chosen) = workspace_override.or(saved) {
            return Ok(Some(chosen.to_owned()));
        }
        return Ok(conversation_workspace().await?.or_else(|| config.workspace_path.clone()));
    };
    if let Some(workspace) = workspace_override {
        return require_claude_turn_workspace(workspace.to_owned()).await.map(Some);
    }
    let available = match can_enter_workspace(saved).await {
        Err(error) if is_missing(&error) || error.has_code("ENOTDIR") => false,
        other => other?,
    };
    if available {
        return Ok(Some(saved.to_owned()));
    }
    // Select the configured fallback before validation. An unavailable pin
    // must never grant access to a different configured or managed folder.
    let fallback = conversation_workspace().await?.or_else(|| config.workspace_path.clone()).unwrap_or_else(|| path::join(&[state_dir, "workspace"]));
    require_claude_turn_workspace(fallback).await.map(Some)
}

/// The settings of the Bot name the same state with their own type.
pub fn session_resume(resume: &instance_config::ResumeState) -> ResumeState {
    ResumeState {
        session_id: resume.session_id.clone(),
        dir_name: resume.dir_name.clone(),
        workspace_path: resume.workspace_path.clone(),
        symlink_path: resume.symlink_path.clone(),
    }
}

pub fn config_resume(resume: ResumeState) -> instance_config::ResumeState {
    let ResumeState { session_id, dir_name, workspace_path, symlink_path } = resume;
    instance_config::ResumeState { session_id, dir_name, workspace_path, symlink_path }
}

/// Whether the conversation has a resume state of its own, also when it is an
/// explicit `null`.
pub fn has_conversation_resume(record: Option<&SessionRecord>) -> bool {
    record.is_some_and(|record| record.resume.is_some())
}

/// Instance-level resume state is accepted only for the session that originally
/// created it. New writes are conversation-scoped; this branch is a one-time
/// compatibility path for pre-migration session.json files.
pub fn resolve_conversation_resume(record: Option<&SessionRecord>, legacy_resume: Option<&ResumeState>) -> Option<ResumeState> {
    let record = record?;
    match &record.resume {
        Some(own) => own.clone(),
        None => legacy_resume.filter(|legacy| legacy.session_id == record.codex_session_id).cloned(),
    }
}

fn scope_legacy_resume_to_record(record: &SessionRecord, legacy_resume: &ResumeState) -> ResumeState {
    if record.codex_session_id == legacy_resume.session_id {
        return legacy_resume.clone();
    }
    // Before resume state became conversation-scoped, its workspace applied to
    // every existing conversation in the instance. Preserve that actual cwd for
    // those records, but never copy the old shared symlink ownership.
    ResumeState { session_id: record.codex_session_id.clone(), symlink_path: None, ..legacy_resume.clone() }
}

/// Move the pre-conversation-scoping `config.json.resume` value onto every
/// session record that previously inherited its instance-wide workspace. Once
/// this succeeds callers may delete the legacy field; future conversations no
/// longer inherit that workspace.
pub async fn migrate_legacy_conversation_resume(store: &SessionStore, legacy_resume: Option<&ResumeState>) -> Res<bool> {
    let Some(legacy_resume) = legacy_resume else { return Ok(false) };
    let inspected = store.inspect().await?;
    if inspected.warning.is_some() || inspected.state.chats.is_empty() {
        return Ok(false);
    }
    for record in inspected.state.chats {
        if record.resume.is_none() {
            let resume = scope_legacy_resume_to_record(&record, legacy_resume);
            store.upsert(SessionRecord { resume: Some(Some(resume)), ..record }).await?;
        }
    }
    Ok(true)
}

/// Removes the state older versions kept for the whole Bot, unless it changed
/// to another session.
pub async fn delete_legacy_resume(state_dir: &str, session_id: String) -> Res {
    update_instance_config(state_dir, move |config| {
        let legacy = config.get("resume").and_then(|resume| resume.get("sessionId")).and_then(|id| id.as_str());
        if legacy == Some(session_id.as_str()) {
            config.shift_remove("resume");
        }
        Ok(())
    })
    .await
}

/// Scope `config.resume` to ONE conversation, in place. v0.1.203 moved /resume
/// workspace bindings from instance config onto per-conversation session
/// records, and the message-turn entry points were updated — but the card-driven
/// entry points (AskUserQuestion choice, archive-continue) kept reading the raw
/// instance config, so a resumed conversation's card follow-up ran in the
/// DEFAULT workspace with the default delivery sandbox. Every entry point that
/// turns a conversation's input into an engine turn must call this before
/// deriving a workspace from the settings.
pub async fn apply_conversation_resume_scope(state_dir: &str, conversation_key: &str, config: &mut InstanceConfig) -> Res {
    let store = SessionStore::new(&path::join(&[state_dir, "session.json"]));
    let mut legacy = config.resume.as_ref().map(session_resume);
    if let Some(migrated) = &legacy
        && migrate_legacy_conversation_resume(&store, Some(migrated)).await?
    {
        delete_legacy_resume(state_dir, migrated.session_id.clone()).await?;
        legacy = None;
        config.resume = None;
    }
    let session = store.find_by_conversation_key_safe(conversation_key).await?;
    let record = session.record;
    let scoped = match session.warning {
        Some(_) => None,
        None => resolve_conversation_resume(record.as_ref(), legacy.as_ref()),
    };
    if let (Some(scoped), Some(record)) = (&scoped, record)
        && record.resume.is_none()
    {
        store.upsert(SessionRecord { resume: Some(Some(scoped.clone())), ..record }).await?;
        delete_legacy_resume(state_dir, scoped.session_id.clone()).await?;
    }
    config.resume = scoped.map(config_resume);
    Ok(())
}

#[cfg(test)]
#[path = "conversation_resume_tests.rs"]
mod tests;
