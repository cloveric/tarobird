//! The cards that continue an earlier session of the engine.
use std::rc::Rc;

use tb_config::instance_config::{load_instance_config, resolve_instance_workspace_path, update_instance_config};
use tb_delivery::delivery::reply_options;
use tb_engine_api::{Engine, Locale};
use tb_js::string::trim;
use tb_js::{AbortController, JsError, Map, Res, Value, fs, path, time};
use tb_locale::{host_t, is_chinese_locale};
use tb_media::message_normalizer::{BridgeChatType, stable_core_numeric_id};
use tb_media::session_scanner::{ScannedSession, scan_recent_antigravity_conversations, scan_recent_claude_sessions};
use tb_state::session_store::{ResumeState, SessionRecord, SessionStatus, SessionStore, SuspendedConversationState};
use tb_state::turn_lock::{BridgeTurnLockOptions, bridge_conversation_lock_id, session_lock_namespace, with_bridge_turn_lock};

use super::CardActionInput;
use tb_cards::command_cards::{ResumeScanCardInput, render_core_resume_scan_card};
use tb_delivery::card_delivery::{CardWithFallback, send_core_card_with_fallback};
use tb_runtime::conversation_resume::{resolve_conversation_resume, session_resume};

/// The engines whose sessions the running engine lists and checks itself.
fn is_harness(engine: Engine) -> bool {
    matches!(engine, Engine::Kimi | Engine::Deepseek | Engine::Pi | Engine::Omp | Engine::Opencode)
}

fn render_core_resume_engine_changed(locale: Locale) -> String {
    host_t!(locale, "这张恢复卡片生成后，bot 引擎已经切换。请重新发送 /resume 获取当前列表。")
}

/// The folder in which the engine of this chat works.
async fn effective_workspace(input: &CardActionInput, config: &tb_config::instance_config::InstanceConfig) -> Res<Option<String>> {
    let of_conversation = input.channel.conversation_workspace(&input.event.chat_id).await?;
    Ok(of_conversation.or_else(|| resolve_instance_workspace_path(config).map(str::to_owned)))
}

/// Lists recent sessions on a new card.
pub(super) async fn handle_resume_scan(input: &CardActionInput, conversation_key: &str, group: bool, locale: Locale, reply_in_thread: bool) -> Res<bool> {
    let Some(state_dir) = &input.state_dir else { return Ok(false) };
    if !input.ensure_access(conversation_key, group, reply_in_thread, "resume").await? {
        return Ok(true);
    }
    let config = load_instance_config(state_dir).await;
    if config.engine == Engine::Codex {
        input.reply(host_t!(locale, "Codex 当前不支持在这里扫描 session，请使用 /resume thread <thread-id>。"), reply_in_thread).await?;
        return Ok(true);
    }
    let workspace = effective_workspace(input, &config).await?;
    let sessions = match (config.engine, &input.bridge) {
        (Engine::Antigravity, _) => scan_recent_antigravity_conversations(24.0).await,
        (Engine::Claude, _) => scan_recent_claude_sessions(1.0).await,
        (engine, Some(bridge)) if is_harness(engine) => {
            let sessions = bridge.list_external_sessions(workspace.as_deref().filter(|cwd| !cwd.is_empty()), Some(20)).await?;
            let scanned = |session: tb_engine_api::ExternalSession| ScannedSession {
                dir_name: session.session_id.clone(),
                display_name: session.title.filter(|title| !title.is_empty()).unwrap_or_else(|| session.session_id.clone()),
                modified_at: session.updated_at.as_deref().and_then(time::parse).unwrap_or(0),
                workspace_path: Some(session.cwd),
                session_id: session.session_id,
            };
            sessions.into_iter().map(scanned).collect()
        }
        _ => Vec::new(),
    };
    let known = config.engine == Engine::Antigravity || is_harness(config.engine);
    let card = render_core_resume_scan_card(&ResumeScanCardInput {
        kind: if known { config.engine } else { Engine::Claude },
        sessions: &sessions,
        locale,
        conversation_key,
        bridge_chat_type: if group { BridgeChatType::Group } else { BridgeChatType::Private },
        reply_in_thread,
    });
    send_core_card_with_fallback(CardWithFallback {
        channel: &input.channel,
        chat_id: &input.event.chat_id,
        card: card.into(),
        fallback_text: &host_t!(locale, "已找到最近 session，但恢复卡片无法显示。"),
        options: reply_options(Some(&input.event.message_id), reply_in_thread),
        locale,
    })
    .await?;
    Ok(true)
}

/// The engine of a session button; `None` for a button that names none of them.
fn resume_engine(value: &Map<String, Value>) -> Option<Engine> {
    let name = value.get("engine").and_then(Value::as_str)?;
    [Engine::Claude, Engine::Antigravity, Engine::Kimi, Engine::Deepseek, Engine::Pi, Engine::Omp, Engine::Opencode]
        .into_iter()
        .find(|engine| engine.as_str() == name)
}

/// The session a button continues.
pub(super) struct Resume {
    engine: Engine,
    session_id: String,
    workspace_path: Option<String>,
    dir_name: Option<String>,
    display_name: Option<String>,
}

impl Resume {
    /// `None`: not a complete action.
    pub(super) fn of(value: &Map<String, Value>) -> Option<Self> {
        let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
        Some(Self {
            engine: resume_engine(value)?,
            session_id: text("sessionId")?,
            workspace_path: text("workspacePath"),
            dir_name: text("dirName"),
            display_name: text("displayName"),
        })
    }
}

/// The button of one session.
pub(super) async fn handle_resume(
    input: &CardActionInput,
    mut resume: Resume,
    conversation_key: &str,
    group: bool,
    locale: Locale,
    reply_in_thread: bool,
) -> Res<bool> {
    let engine = resume.engine;
    let Some(state_dir) = &input.state_dir else { return Ok(false) };
    if !input.ensure_access(conversation_key, group, reply_in_thread, "resume").await? {
        return Ok(true);
    }
    let config = load_instance_config(state_dir).await;
    if config.engine != engine {
        input.reply(render_core_resume_engine_changed(locale), reply_in_thread).await?;
        return Ok(true);
    }
    if is_harness(engine) {
        let engine_name = match engine {
            Engine::Omp => "oh-my-pi",
            Engine::Pi => "Pi",
            Engine::Opencode => "OpenCode",
            Engine::Deepseek => "DeepSeek Harness",
            _ => "Kimi",
        };
        let Some(bridge) = &input.bridge else {
            input.reply(host_t!(locale, "当前 {0} runtime 无法验证 session id。", engine_name), reply_in_thread).await?;
            return Ok(true);
        };
        let validated = async {
            let workspace = effective_workspace(input, &config).await?;
            bridge.validate_codex_thread(&resume.session_id, workspace.as_deref().filter(|cwd| !cwd.is_empty())).await
        }
        .await;
        let Some(session) = validated.ok().flatten().filter(|session| !session.cwd.is_empty()) else {
            input.reply(host_t!(locale, "无法加载 {0} session：{1}", engine_name, resume.session_id), reply_in_thread).await?;
            return Ok(true);
        };
        resume.workspace_path = Some(session.cwd);
        resume.display_name = Some(session.title.filter(|title| !title.is_empty()).unwrap_or_else(|| session.session_id.clone()));
        resume.dir_name = Some(session.session_id);
    }
    let result = apply_core_resume_card_action(state_dir, conversation_key, resume, locale).await?;
    input.reply(result, reply_in_thread).await?;
    Ok(true)
}

async fn apply_core_resume_card_action(state_dir: &str, conversation_key: &str, resume: Resume, locale: Locale) -> Res<String> {
    let namespace = session_lock_namespace(&path::join(&[state_dir, "session.json"])).await?;
    // Cards bypass the ordinary message queue. Use the Bridge's lock, but refuse
    // contention instead of switching later after the card request has timed out.
    // This signal cancels only this lock wait, never the running engine turn.
    let (controller, busy) = (AbortController::new(), JsError::new("resume_card_conversation_busy"));
    let options = {
        let (waiting, busy) = (controller.clone(), busy.clone());
        BridgeTurnLockOptions {
            signal: Some(controller.signal()),
            wait_notify_after_ms: Some(0),
            on_wait: Some(Rc::new(move |_| {
                waiting.abort_with(busy.clone());
                Box::pin(async { Ok(()) })
            })),
            ..BridgeTurnLockOptions::default()
        }
    };
    let id = bridge_conversation_lock_id(stable_core_numeric_id(conversation_key), None, Some(conversation_key), Some(&namespace));
    let (state_dir, key) = (state_dir.to_owned(), conversation_key.to_owned());
    match with_bridge_turn_lock(&id, move || apply_core_resume_card_action_unlocked(state_dir, key, resume, locale), options).await {
        Err(error) if error.same(&busy) => Ok(host_t!(locale, "当前对话有其他操作正在进行，请结束后再恢复会话。")),
        result => result,
    }
}

/// The real path of a folder that exists.
async fn existing_directory(candidate: &str) -> Res<String> {
    let real = fs::realpath(candidate).await?;
    if fs::stat(&real).await?.is_dir { Ok(real) } else { Err("not a directory".into()) }
}

async fn apply_core_resume_card_action_unlocked(state_dir: String, conversation_key: String, resume: Resume, locale: Locale) -> Res<String> {
    let Resume { engine, session_id, workspace_path, dir_name, display_name } = resume;
    let store = SessionStore::new(&path::join(&[&state_dir, "session.json"]));
    let config = load_instance_config(&state_dir).await;
    if config.engine != engine {
        return Ok(render_core_resume_engine_changed(locale));
    }
    let workspace = if engine == Engine::Antigravity {
        None
    } else {
        let Some(candidate) = workspace_path.filter(|path| !trim(path).is_empty()) else {
            return Ok(host_t!(locale, "无法恢复这个 session：工作区路径未知。"));
        };
        match existing_directory(&candidate).await {
            Ok(workspace) => Some(workspace),
            Err(_) => return Ok(host_t!(locale, "无法恢复这个 session：工作区路径不是一个有效的目录。")),
        }
    };
    let existing = store.find_by_conversation_key_safe(&conversation_key).await?.record;
    let legacy = config.resume.as_ref().map(session_resume);
    let current_resume = resolve_conversation_resume(existing.as_ref(), legacy.as_ref());
    let next_resume = workspace.as_ref().map(|workspace| ResumeState {
        session_id: session_id.clone(),
        dir_name: dir_name.unwrap_or_else(|| session_id.clone()),
        workspace_path: workspace.clone(),
        symlink_path: None,
    });
    let record = SessionRecord {
        telegram_chat_id: stable_core_numeric_id(&conversation_key),
        conversation_key: Some(conversation_key),
        codex_session_id: session_id.clone(),
        status: SessionStatus::Idle,
        updated_at: time::now_iso(),
        resume: Some(next_resume),
        suspended_previous: suspended_previous_snapshot(existing, current_resume),
        ..SessionRecord::default()
    };
    store.upsert(record).await?;
    update_instance_config(&state_dir, |config| {
        config.shift_remove("resume");
        Ok(())
    })
    .await?;
    let Some(workspace) = workspace else {
        return Ok(host_t!(locale, "已绑定 Antigravity conversation：{0}\n\n发送消息继续对话，完成后发 /detach 断开。", session_id));
    };
    let bound = match engine {
        Engine::Kimi => "已绑定 Kimi session：{0}\n工作区：{1}\n\n发送消息继续对话，完成后发 /detach 断开。",
        Engine::Pi => "已绑定 Pi session：{0}\n工作区：{1}\n\n发送消息继续对话，完成后发 /detach 断开。",
        Engine::Opencode => "已绑定 OpenCode session：{0}\n工作区：{1}\n\n发送消息继续对话，完成后发 /detach 断开。",
        Engine::Deepseek => "已绑定 DeepSeek Harness session：{0}\n工作区：{1}\n\n发送消息继续对话，完成后发 /detach 断开。",
        Engine::Omp if is_chinese_locale(locale) => {
            return Ok(format!("已绑定 omp session：{session_id}\n工作区：{workspace}\n\n发送消息继续对话，完成后发 /detach 断开。"));
        }
        Engine::Omp => {
            return Ok(format!("Attached omp session: {session_id}\nWorkspace: {workspace}\n\nSend a message to continue. Use /detach when done."));
        }
        _ => {
            let name = display_name.unwrap_or(session_id);
            return Ok(host_t!(locale, "已恢复 session：{0}\n工作区：{1}\n\n发送消息继续对话，完成后发 /detach 断开。", name, workspace));
        }
    };
    Ok(host_t!(locale, bound, session_id, workspace))
}

/// What `/detach` returns to. The conversation from before the first resume
/// stays, however many sessions are continued one after the other.
fn suspended_previous_snapshot(existing: Option<SessionRecord>, current_resume: Option<ResumeState>) -> Option<SuspendedConversationState> {
    let (session_id, suspended) = existing.map_or((None, None), |record| (Some(record.codex_session_id), record.suspended_previous));
    if suspended.is_some() {
        return suspended;
    }
    if session_id.as_deref().unwrap_or_default().is_empty() && current_resume.is_none() {
        return None;
    }
    Some(SuspendedConversationState { session_id, resume: current_resume })
}
