//! `src/core/shared/session-commands.ts`: `/reset`, `/resume` and `/detach`.
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use tb_config::instance_config::update_instance_config;
use tb_core_api::Bridge;
use tb_delivery::shared::turn_bookkeeping::{CommandSuccess, append_command_success_audit_event_best_effort};
use tb_engine_api::{Engine, Locale};
use tb_js::path::join;
use tb_js::promise::LocalFuture;
use tb_js::string::{is_uuid, trim};
use tb_js::time::{now_iso, now_ms};
use tb_js::{Res, Value, bail, fs, json, number, re};
use tb_locale::{host_t, is_chinese_locale};
use tb_media::command_detection::is_reset_command;
use tb_media::message_renderer::render_session_reset_message;
use tb_media::session_scanner::{self, MAX_FORMATTED_ANTIGRAVITY_CONVERSATIONS, ScannedSession};
use tb_runtime::conversation_resume::resolve_conversation_resume;
use tb_runtime::session_manager::session_state_error;
use tb_state::conversation_key::get_conversation_key;
use tb_state::session_store::{ResumeState, SessionRecord, SessionStatus, SessionStore, SuspendedConversationState};
use tb_state::turn_lock::{BridgeTurnLockOptions, bridge_conversation_lock_id, session_lock_namespace, with_bridge_turn_lock};

use super::{CommandMessage, Reply, turn_context};

const RESUME_SCAN_TTL_MS: i64 = 10 * 60 * 1000;
const HARNESS_SESSIONS: usize = 20;

struct PendingScan {
    kind: Engine,
    scanned_at: i64,
    sessions: Vec<ScannedSession>,
}

thread_local! {
    /// The numbered list each conversation was shown last.
    static PENDING_RESUME_SCANS: RefCell<HashMap<String, PendingScan>> = RefCell::default();
}

/// Tests cannot wait ten minutes of real time.
#[cfg(test)]
pub(crate) fn make_resume_scans_older(by_ms: i64) {
    PENDING_RESUME_SCANS.with_borrow_mut(|scans| scans.values_mut().for_each(|scan| scan.scanned_at -= by_ms));
}

fn remember_scan(conversation_key: &str, kind: Engine, sessions: &[ScannedSession]) {
    PENDING_RESUME_SCANS.with_borrow_mut(|scans| {
        if sessions.is_empty() {
            scans.remove(conversation_key);
        } else {
            scans.insert(conversation_key.to_owned(), PendingScan { kind, scanned_at: now_ms(), sessions: sessions.to_vec() });
        }
    });
}

fn forget_scan(conversation_key: &str) {
    PENDING_RESUME_SCANS.with_borrow_mut(|scans| scans.remove(conversation_key));
}

/// The session with this number in the list, if the list still counts.
fn picked_session(conversation_key: &str, kind: Engine, pick: f64) -> Option<ScannedSession> {
    PENDING_RESUME_SCANS.with_borrow_mut(|scans| {
        let scan = scans.get(conversation_key)?;
        if scan.kind != kind || now_ms() - scan.scanned_at > RESUME_SCAN_TTL_MS {
            scans.remove(conversation_key);
            return None;
        }
        let index = (pick <= scan.sessions.len() as f64).then_some(pick as usize)?;
        scan.sessions.get(index.checked_sub(1)?).cloned()
    })
}

#[derive(Clone, Debug, PartialEq)]
enum ResumeCommand {
    Scan,
    Pick(f64),
    Thread(String),
    Session(String),
    Conversation(String),
    Invalid,
}

fn parse_resume_command(text: &str) -> Option<ResumeCommand> {
    let trimmed = trim(text);
    let pattern = re!(r"^\/resume(?:@\w+)?(?:\s+(.+))?$", "i");
    let argument = trim(pattern.exec(trimmed)?.at(1));
    if argument.is_empty() {
        return Some(ResumeCommand::Scan);
    }
    if let Some(found) = re!(r"^thread\s+(\S+)$", "i").exec(argument) {
        return Some(ResumeCommand::Thread(found.at(1).to_owned()));
    }
    if let Some(found) = re!(r"^(?:conversation|conv)\s+(\S+)$", "i").exec(argument) {
        return Some(ResumeCommand::Conversation(found.at(1).to_owned()));
    }
    if let Some(found) = re!(r"^session\s+(\S+)$", "i").exec(argument) {
        return Some(ResumeCommand::Session(found.at(1).to_owned()));
    }
    let bare = argument.strip_prefix('[').and_then(|rest| rest.strip_suffix(']')).map_or(argument, trim);
    if is_uuid(bare) {
        return Some(ResumeCommand::Session(bare.to_lowercase()));
    }
    let number = number::from_text(argument);
    Some(if number.fract() == 0.0 && number >= 1.0 { ResumeCommand::Pick(number) } else { ResumeCommand::Invalid })
}

fn is_detach_command(text: &str) -> bool {
    re!(r"^\/detach(?:@\w+)?(?:\s|$)", "i").test(trim(text))
}

fn is_antigravity_conversation_id(value: &str) -> bool {
    re!(r"^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$").test(value)
}

/// What a conversation returns to on `/detach`: the first state before any
/// `/resume`, not the one resumed in between.
fn suspended_previous(existing: Option<&SessionRecord>, current_resume: Option<ResumeState>) -> Option<SuspendedConversationState> {
    if let Some(previous) = existing.and_then(|record| record.suspended_previous.clone()) {
        return Some(previous);
    }
    if existing.is_none_or(|record| record.codex_session_id.is_empty()) && current_resume.is_none() {
        return None;
    }
    Some(SuspendedConversationState { session_id: existing.map(|record| record.codex_session_id.clone()), resume: current_resume })
}

/// Where the sessions of Claude Code and Antigravity on this computer are read.
pub trait LocalSessions {
    fn recent_claude(&self, hours: f64) -> LocalFuture<'static, Res<Vec<ScannedSession>>>;
    fn find_claude(&self, session_id: &str) -> LocalFuture<'static, Res<Option<ScannedSession>>>;
    fn recent_antigravity(&self, hours: f64) -> LocalFuture<'static, Res<Vec<ScannedSession>>>;
}

/// The real files.
pub struct HomeSessions;

impl LocalSessions for HomeSessions {
    fn recent_claude(&self, hours: f64) -> LocalFuture<'static, Res<Vec<ScannedSession>>> {
        Box::pin(async move { Ok(session_scanner::scan_recent_claude_sessions(hours).await) })
    }
    fn find_claude(&self, session_id: &str) -> LocalFuture<'static, Res<Option<ScannedSession>>> {
        let session_id = session_id.to_owned();
        Box::pin(async move { session_scanner::find_claude_session(&session_id).await })
    }
    fn recent_antigravity(&self, hours: f64) -> LocalFuture<'static, Res<Vec<ScannedSession>>> {
        Box::pin(async move { Ok(session_scanner::scan_recent_antigravity_conversations(hours).await) })
    }
}

/// Shows the sessions of an engine to pick from.
pub type SendResumeScanResult = Rc<dyn Fn(Engine, Vec<ScannedSession>) -> LocalFuture<'static, Res>>;

#[derive(Clone)]
pub struct LocalSessionCommand {
    pub state_dir: String,
    pub started_at: i64,
    pub locale: Locale,
    pub engine: Engine,
    pub resume: Option<ResumeState>,
    pub workspace_override: Option<String>,
    pub message: CommandMessage,
    pub instance_name: String,
    pub reply: Reply,
    pub session_store: SessionStore,
    pub bridge: Bridge,
    pub local_sessions: Rc<dyn LocalSessions>,
    pub send_resume_scan_result: SendResumeScanResult,
}

/// Whether the text was one of the three commands.
pub async fn handle_local_session_core_command(mut input: LocalSessionCommand) -> Res<bool> {
    // omp has /new and /clear only in its terminal. As a message they would reach the model, which then claims to have done it.
    if input.engine == Engine::Omp && re!(r"^\/(?:new|clear)$", "i").test(trim(&input.message.text)) {
        input.message.text = "/reset".to_owned();
    }
    if !re!(r"^\/(?:reset|resume|detach)(?:@\w+)?(?:\s|$)", "i").test(trim(&input.message.text)) {
        return Ok(false);
    }
    let namespace = session_lock_namespace(&join(&[&input.state_dir, "session.json"])).await?;
    let lock = bridge_conversation_lock_id(input.message.chat_id, None, Some(&input.message.conversation_key), Some(&namespace));
    with_bridge_turn_lock(&lock, move || async move { input.run_and_release().await }, BridgeTurnLockOptions::default()).await
}

/// The engines whose sessions the Bot's own runtime lists, with their names.
fn harness_name(engine: Engine) -> Option<&'static str> {
    match engine {
        Engine::Omp => Some("omp"),
        Engine::Pi => Some("Pi"),
        Engine::Opencode => Some("OpenCode"),
        Engine::Deepseek => Some("DeepSeek Harness"),
        Engine::Kimi => Some("Kimi"),
        _ => None,
    }
}

/// Both the current session and one the conversation can return to may own a process.
fn session_ids(record: &SessionRecord) -> impl Iterator<Item = &str> {
    let current = record.codex_session_id.as_str();
    let previous = record.suspended_previous.as_ref().and_then(|previous| previous.session_id.as_deref());
    std::iter::once(current).chain(previous.filter(|id| *id != current)).filter(|id| !id.is_empty())
}

fn uses_session(record: &SessionRecord, session_id: &str) -> bool {
    session_ids(record).any(|id| id == session_id)
}

/// The owner has put these conversations away: the engine need not keep a
/// process ready for them. One that still works ends after its work, and a
/// conversation that comes back starts another.
pub async fn release_conversation_sessions(session_store: &SessionStore, conversation_keys: &[String], release_session: impl Fn(&str)) -> Res {
    let inspected = session_store.inspect().await?;
    if inspected.warning.is_some() {
        return Ok(());
    }
    let (away, kept): (Vec<_>, Vec<_>) =
        inspected.state.chats.iter().partition(|record| record.conversation_key.as_ref().is_some_and(|key| conversation_keys.contains(key)));
    for id in away.into_iter().flat_map(session_ids) {
        if !kept.iter().any(|other| uses_session(other, id)) {
            release_session(id);
        }
    }
    Ok(())
}

impl LocalSessionCommand {
    /// Lets the engine end the process of a session that no conversation uses any more.
    async fn run_and_release(&self) -> Res<bool> {
        let before = self.session_store.find_by_conversation_key_safe(&self.message.conversation_key).await?.record;
        let handled = self.run().await?;
        if let Some(before) = before {
            let inspected = self.session_store.inspect().await?;
            if inspected.warning.is_none() {
                for id in session_ids(&before) {
                    if !inspected.state.chats.iter().any(|record| uses_session(record, id)) {
                        self.bridge.release_session(id);
                    }
                }
            }
        }
        Ok(handled)
    }

    async fn run(&self) -> Res<bool> {
        if is_reset_command(&self.message.text) {
            self.reset().await?;
        } else if let Some(command) = parse_resume_command(&self.message.text) {
            match (harness_name(self.engine), self.engine) {
                (Some(name), _) => self.resume_harness(name, command).await?,
                (None, Engine::Antigravity) => self.resume_antigravity(command).await?,
                (None, Engine::Codex) => self.resume_codex(command).await?,
                _ => self.resume_claude(command).await?,
            }
        } else if is_detach_command(&self.message.text) {
            self.detach().await?;
        } else {
            return Ok(false);
        }
        Ok(true)
    }

    async fn send(&self, text: &str) -> Res {
        (self.reply)(text.to_owned()).await
    }

    async fn audit(&self, command: &str, text: &str, metadata: Value) {
        let done = CommandSuccess { started_at: self.started_at, command, response_text: Some(text), metadata };
        let context = turn_context(&self.instance_name, &self.reply);
        append_command_success_audit_event_best_effort(&self.state_dir, &context, &self.message, done).await;
    }

    async fn answer(&self, command: &str, text: &str, metadata: Value) -> Res {
        self.send(text).await?;
        self.audit(command, text, metadata).await;
        Ok(())
    }

    /// `metadata: { engine, rejected }`
    async fn refuse(&self, text: &str, reason: &str) -> Res {
        self.answer("resume", text, json!({ "engine": self.engine.as_str(), "rejected": reason })).await
    }

    async fn current(&self) -> Res<(Option<SessionRecord>, Option<ResumeState>)> {
        let current = self.session_store.find_by_conversation_key_safe(&self.message.conversation_key).await?;
        let resume = match current.warning {
            Some(_) => None,
            None => resolve_conversation_resume(current.record.as_ref(), self.resume.as_ref()),
        };
        Ok((current.record, resume))
    }

    async fn forget_config_resume(&self) -> Res {
        update_instance_config(&self.state_dir, |config| {
            config.shift_remove("resume");
            Ok(())
        })
        .await
    }

    fn record(&self, session_id: &str) -> SessionRecord {
        let own_key = self.message.conversation_key != get_conversation_key(self.message.chat_id, None);
        SessionRecord {
            telegram_chat_id: self.message.chat_id,
            conversation_key: own_key.then(|| self.message.conversation_key.clone()),
            codex_session_id: session_id.to_owned(),
            status: SessionStatus::Idle,
            updated_at: now_iso(),
            ..SessionRecord::default()
        }
    }

    /// Binds the conversation and keeps what it leaves for `/detach`.
    async fn bind(&self, session_id: &str, resume: Option<ResumeState>) -> Res {
        let existing = self.session_store.find_by_conversation_key_safe(&self.message.conversation_key).await?.record;
        let current = resolve_conversation_resume(existing.as_ref(), self.resume.as_ref());
        let suspended = suspended_previous(existing.as_ref(), current);
        self.session_store.upsert(SessionRecord { resume: Some(resume), suspended_previous: suspended, ..self.record(session_id) }).await?;
        self.forget_config_resume().await
    }

    async fn reset(&self) -> Res {
        let inspected = self.session_store.inspect().await?;
        if inspected.warning.is_some() {
            return Err(session_state_error(inspected.repairable.unwrap_or(false)));
        }
        let (_, resume) = self.current().await?;
        remove_old_link(resume.as_ref()).await;
        self.session_store.remove_by_conversation_key(&self.message.conversation_key).await?;
        self.forget_config_resume().await?;
        self.answer("reset", &render_session_reset_message(false, self.locale), json!({})).await
    }

    async fn harness_sessions(&self) -> Res<Vec<ScannedSession>> {
        // OMP lists by its own profile, not by folder.
        let cwd = self.workspace_override.as_deref().filter(|cwd| self.engine != Engine::Omp && !cwd.is_empty());
        let sessions = self.bridge.list_external_sessions(cwd, Some(HARNESS_SESSIONS)).await?;
        let listed = sessions.into_iter().map(|session| ScannedSession {
            dir_name: session.session_id.clone(),
            workspace_path: Some(session.cwd),
            modified_at: session.updated_at.as_deref().and_then(tb_js::time::parse).unwrap_or(0),
            display_name: session.title.filter(|title| !title.is_empty()).unwrap_or_else(|| session.session_id.clone()),
            session_id: session.session_id,
        });
        Ok(listed.take(MAX_FORMATTED_ANTIGRAVITY_CONVERSATIONS).collect())
    }

    async fn resume_harness(&self, name: &str, command: ResumeCommand) -> Res {
        let (locale, key) = (self.locale, &self.message.conversation_key);
        let (session_id, selected) = match command {
            ResumeCommand::Scan => {
                let sessions = self.harness_sessions().await?;
                remember_scan(key, self.engine, &sessions);
                let text = if sessions.is_empty() {
                    host_t!(locale, "没有找到 {0} session。", name)
                } else {
                    let mut lines = vec![host_t!(locale, "{0} sessions：", name)];
                    lines.extend((1..).zip(&sessions).map(|(number, session)| format!("{number}. [{}] {}", session.display_name, session.session_id)));
                    lines.push(host_t!(locale, "\n回复 /resume <编号> 继续。"));
                    lines.join("\n")
                };
                let scanned = sessions.len();
                (self.send_resume_scan_result)(self.engine, sessions).await?;
                self.audit("resume", &text, json!({ "engine": self.engine.as_str(), "scanned": scanned })).await;
                return Ok(());
            }
            ResumeCommand::Pick(pick) => {
                let Some(session) = picked_session(key, self.engine, pick) else {
                    return self.refuse(&host_t!(locale, "无效选择，请先发 /resume 扫描 {0} session。", name), "invalid-pick").await;
                };
                forget_scan(key);
                (session.session_id.clone(), Some(session))
            }
            ResumeCommand::Session(session_id) => (session_id, None),
            _ => return self.refuse(&host_t!(locale, "用法: /resume、/resume <编号> 或 /resume session <session-id>"), "invalid-session-arg").await,
        };
        let workspace = match self.harness_workspace(name, &session_id, selected.as_ref()).await {
            Ok(workspace) => workspace,
            Err(error) => {
                let unsupported = re!("validation unsupported|listing unsupported", "i").test(error.message());
                return if unsupported {
                    self.refuse(&host_t!(locale, "当前 {0} runtime 无法验证 session id。", name), "session-validation-unavailable").await
                } else {
                    self.refuse(&host_t!(locale, "无法加载 {0} session：{1}", name, &session_id), "session-load-failed").await
                };
            }
        };
        let dir_name = selected.map_or_else(|| session_id.clone(), |session| session.dir_name);
        let resume = ResumeState { session_id: session_id.clone(), dir_name, workspace_path: workspace.clone(), symlink_path: None };
        self.bind(&session_id, Some(resume)).await?;
        let text = host_t!(locale, "已绑定 {0} session：{1}\n工作区：{2}\n\n发送消息继续对话，完成后发 /detach 断开。", name, &session_id, workspace);
        self.answer("resume", &text, json!({ "engine": self.engine.as_str(), "sessionId": session_id })).await
    }

    async fn harness_workspace(&self, name: &str, session_id: &str, selected: Option<&ScannedSession>) -> Res<String> {
        let chosen = self.workspace_override.as_deref().filter(|workspace| !workspace.is_empty());
        let validated = self.bridge.validate_codex_thread(session_id, chosen).await?;
        let candidate = validated.map(|session| session.cwd).or_else(|| selected.and_then(|session| session.workspace_path.clone()));
        let Some(candidate) = candidate.filter(|candidate| !candidate.is_empty()) else { bail!("{name} session workspace is unavailable") };
        let workspace = fs::realpath(&candidate).await?;
        if !fs::stat(&workspace).await?.is_dir {
            bail!("{name} session workspace is not a directory");
        }
        Ok(workspace)
    }

    async fn resume_antigravity(&self, command: ResumeCommand) -> Res {
        let (locale, key) = (self.locale, &self.message.conversation_key);
        let conversation_id = match command {
            ResumeCommand::Scan => {
                let sessions = self.local_sessions.recent_antigravity(24.0).await?;
                let text = session_scanner::format_antigravity_conversation_list(&sessions, locale);
                let scanned = sessions.len();
                let selectable: Vec<_> = sessions.into_iter().take(MAX_FORMATTED_ANTIGRAVITY_CONVERSATIONS).collect();
                remember_scan(key, Engine::Antigravity, &selectable);
                (self.send_resume_scan_result)(Engine::Antigravity, selectable).await?;
                self.audit("resume", &text, json!({ "engine": "antigravity", "scanned": scanned })).await;
                return Ok(());
            }
            ResumeCommand::Pick(pick) => {
                let Some(session) = picked_session(key, Engine::Antigravity, pick) else {
                    return self.refuse(&host_t!(locale, "无效选择，请先发 /resume 扫描 Antigravity conversation。"), "invalid-pick").await;
                };
                forget_scan(key);
                session.session_id
            }
            ResumeCommand::Conversation(conversation_id) => conversation_id,
            _ => {
                let text = host_t!(locale, "用法: /resume、/resume <编号> 或 /resume conversation <conversation-id>。");
                return self.answer("resume", &text, json!({ "rejected": "invalid-antigravity-arg" })).await;
            }
        };
        if !is_antigravity_conversation_id(&conversation_id) {
            let text = host_t!(locale, "Antigravity conversation id 无效。请使用 /resume 扫描最近 conversation，或发送 /resume conversation <uuid>。");
            return self.refuse(&text, "invalid-conversation-id").await;
        }
        self.bind(&conversation_id, None).await?;
        let text = host_t!(locale, "已绑定 Antigravity conversation：{0}\n\n发送消息继续对话，完成后发 /detach 断开。", &conversation_id);
        self.answer("resume", &text, json!({ "conversationId": conversation_id })).await
    }

    async fn resume_codex(&self, command: ResumeCommand) -> Res {
        let locale = self.locale;
        let ResumeCommand::Thread(thread_id) = command else {
            let text = host_t!(locale, "Codex 请使用 /resume thread <thread-id>。普通 /resume 扫描仅适用于 Claude。");
            return self.answer("resume", &text, json!({ "rejected": "codex-requires-thread-id" })).await;
        };
        let chosen = self.workspace_override.as_deref().filter(|workspace| !workspace.is_empty());
        if let Err(error) = self.bridge.validate_codex_thread(&thread_id, chosen).await {
            let (text, reason) = refused_thread(error.message(), &thread_id, locale);
            return self.answer("resume", &text, json!({ "rejected": reason })).await;
        }
        self.bind(&thread_id, None).await?;
        let text = host_t!(locale, "已绑定 Codex thread：{0}\n\n发送消息继续对话，完成后发 /detach 断开。", &thread_id);
        self.answer("resume", &text, json!({ "threadId": thread_id })).await
    }

    async fn resume_claude(&self, command: ResumeCommand) -> Res {
        let (locale, key) = (self.locale, &self.message.conversation_key);
        let usable = match &command {
            ResumeCommand::Scan | ResumeCommand::Pick(_) => true,
            ResumeCommand::Session(session_id) => is_uuid(session_id),
            _ => false,
        };
        if !usable {
            let text = host_t!(locale, "用法：/resume 扫描后按编号选择，或 /resume <完整 session ID> 直接绑定本机 Claude 会话。");
            return self.answer("resume", &text, json!({ "rejected": "invalid-arg" })).await;
        }
        let (text, pick, session_id) = match command {
            ResumeCommand::Session(session_id) => {
                let (picked, missing) = match self.local_sessions.find_claude(&session_id).await {
                    Ok(picked) => (picked, "此主机未找到该 Claude session ID。请核对 ID 及运行 Bot 的主机；当前对话未改变。"),
                    Err(_) => (None, "无法安全读取此 Claude 会话，请检查主机文件访问权限及是否存在重复 ID。当前对话未改变。"),
                };
                // Reading the list drops it when it has expired.
                let _ = picked_session(key, Engine::Claude, 0.0);
                (self.bind_claude(picked, missing).await?, Value::Null, session_id.into())
            }
            ResumeCommand::Pick(pick) => {
                let picked = picked_session(key, Engine::Claude, pick);
                (self.bind_claude(picked, "无效选择，请先发 /resume 扫描。").await?, number::to_value(pick), Value::Null)
            }
            _ => {
                let sessions = self.local_sessions.recent_claude(1.0).await?;
                remember_scan(key, Engine::Claude, &sessions);
                let text = session_scanner::format_session_list(&sessions, locale);
                (self.send_resume_scan_result)(Engine::Claude, sessions).await?;
                (text, Value::Null, Value::Null)
            }
        };
        self.audit("resume", &text, json!({ "pick": pick, "sessionId": session_id })).await;
        Ok(())
    }

    /// Answers and returns the answer.
    async fn bind_claude(&self, picked: Option<ScannedSession>, missing: &str) -> Res<String> {
        let locale = self.locale;
        let text = match picked {
            None => host_t!(locale, missing),
            Some(picked) => {
                forget_scan(&self.message.conversation_key);
                match picked.workspace_path.filter(|path| !path.is_empty()) {
                    None => host_t!(
                        locale,
                        "无法从 session 元数据确认工作区路径（{0}），当前对话未改变。请先在主机 Claude CLI 中打开此会话后重试。",
                        picked.dir_name
                    ),
                    Some(workspace) => {
                        let session_id = picked.session_id;
                        let resume =
                            ResumeState { session_id: session_id.clone(), dir_name: picked.dir_name, workspace_path: workspace.clone(), symlink_path: None };
                        self.bind(&session_id, Some(resume)).await?;
                        host_t!(
                            locale,
                            "已绑定 session：{0}\n工作区：{1}\n\n发送下一条消息时由 Claude 加载并继续；大会话可能需要较长时间。完成后发 /detach 返回之前的对话。",
                            session_id,
                            workspace
                        )
                    }
                }
            }
        };
        self.send(&text).await?;
        Ok(text)
    }

    async fn detach(&self) -> Res {
        let key = &self.message.conversation_key;
        let (record, resume) = self.current().await?;
        let text = if let Some(previous) = record.and_then(|record| record.suspended_previous) {
            match previous.session_id.filter(|session_id| !session_id.is_empty()) {
                Some(session_id) => self.session_store.upsert(SessionRecord { resume: Some(previous.resume), ..self.record(&session_id) }).await?,
                None => drop(self.session_store.remove_by_conversation_key(key).await?),
            }
            self.forget_config_resume().await?;
            back_to_previous(self.engine)
        } else if resume.is_some() {
            remove_old_link(resume.as_ref()).await;
            self.session_store.remove_by_conversation_key(key).await?;
            self.forget_config_resume().await?;
            "已断开恢复的 session，回到 bot 默认工作区。"
        } else if let Some((removed, absent)) = detached_texts(self.engine) {
            if self.session_store.remove_by_conversation_key(key).await? { removed } else { absent }
        } else {
            "当前没有恢复的 session。"
        };
        self.answer("detach", &host_t!(self.locale, text), json!({})).await
    }
}

/// Earlier versions linked the session folder; new ones share it directly.
async fn remove_old_link(resume: Option<&ResumeState>) {
    let Some(link) = resume.and_then(|resume| resume.symlink_path.as_deref()).filter(|link| !link.is_empty()) else { return };
    if fs::lstat(link).await.is_ok_and(|info| info.is_symlink) {
        let _ = fs::unlink(link).await;
    }
}

/// The answer and the reason for the log.
fn refused_thread(detail: &str, thread_id: &str, locale: Locale) -> (String, &'static str) {
    if re!("already has an active writer", "i").test(detail) {
        // The adapter names the program that holds the thread, in Chinese.
        let diagnosis = re!(r"\n\s*\n").split(detail).into_iter().skip(1).collect::<Vec<_>>().join("\n\n");
        let diagnosis = trim(&diagnosis);
        let body = if is_chinese_locale(locale) && !diagnosis.is_empty() {
            diagnosis.to_owned()
        } else {
            host_t!(locale, "该会话正被另一个 Codex 进程占用。结束占用方后重试；重启本 bot 无效。")
        };
        return (host_t!(locale, "Codex thread 正被占用：{0}\n\n{1}", thread_id, body), "thread-active-writer");
    }
    if re!("could not resume thread|thread not found|no rollout found", "i").test(detail) {
        return (host_t!(locale, "未找到 Codex thread：{0}\n\n请检查 thread id 后重试。", thread_id), "thread-not-found");
    }
    let text = if re!("validation unsupported", "i").test(detail) {
        host_t!(locale, "当前 Codex runtime 无法为 /resume thread 验证外部 thread id。")
    } else {
        host_t!(locale, "验证 Codex thread 失败：{0}", thread_id)
    };
    (text, "thread-validation-unavailable")
}

fn back_to_previous(engine: Engine) -> &'static str {
    match engine {
        Engine::Codex => "已断开当前 Codex thread，并恢复到 /resume 之前的对话。",
        Engine::Antigravity => "已断开当前 Antigravity conversation，并恢复到 /resume 之前的对话。",
        Engine::Kimi => "已断开当前 Kimi session，并恢复到 /resume 之前的对话。",
        Engine::Deepseek => "已断开当前 DeepSeek Harness session，并恢复到 /resume 之前的对话。",
        Engine::Pi => "已断开当前 Pi session，并恢复到 /resume 之前的对话。",
        Engine::Omp => "已断开当前 omp session，并恢复到 /resume 之前的对话。",
        Engine::Opencode => "已断开当前 OpenCode session，并恢复到 /resume 之前的对话。",
        _ => "已断开恢复的 session，并恢复到 /resume 之前的对话。",
    }
}

/// The answers with and without a bound session, for the engines whose
/// `/detach` also ends an ordinary conversation.
fn detached_texts(engine: Engine) -> Option<(&'static str, &'static str)> {
    Some(match engine {
        Engine::Codex => ("已断开当前 Codex thread。下一条消息会新建 thread。", "当前没有绑定的 Codex thread。"),
        Engine::Antigravity => ("已断开当前 Antigravity conversation。下一条消息会新建 conversation。", "当前没有绑定的 Antigravity conversation。"),
        Engine::Kimi => ("已断开当前 Kimi session。下一条消息会新建 session。", "当前没有绑定的 Kimi session。"),
        Engine::Pi => ("已断开当前 Pi 会话。下一条消息会新建会话。", "当前没有绑定的 Pi 会话。"),
        Engine::Omp => ("已断开当前 omp 会话。下一条消息会新建会话。", "当前没有绑定的 omp 会话。"),
        Engine::Opencode => ("已断开当前 OpenCode session。下一条消息会新建 session。", "当前没有绑定的 OpenCode session。"),
        Engine::Deepseek => ("已断开当前 DeepSeek Harness session。下一条消息会新建 session。", "当前没有绑定的 DeepSeek Harness session。"),
        _ => return None,
    })
}
