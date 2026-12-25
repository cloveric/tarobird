//! Who may start a turn, and in which session and folder it runs
//! (`core-service-compat.test.ts`, `claude-resume-workspace.test.ts`,
//! `saved-workspaces.test.ts`). The folder is what the engine call names; how
//! the bridge starts a process in it is tested there.
use tb_core_api::{QueueCard, RECEIPT_DEFERRED_ERROR};
use tb_js::{AbortController, JsError, json, time};
use tb_media::message_normalizer::{build_core_conversation_key, stable_core_numeric_id};
use tb_state::session_store::{ResumeState, SessionRecord, SessionStatus, SessionStore, SuspendedConversationState};

use super::*;

fn refused(text: Option<&str>) -> Option<AccessDecision> {
    Some(AccessDecision::Reply { text: text.map(str::to_owned), single_chat_locked: false })
}

#[test]
fn a_user_without_access_is_told_and_nothing_runs() {
    for (locale, text, expected) in [("zh", Some("此私聊尚未授权。"), "此私聊尚未授权。"), ("en", None, "Current chat is not authorized.")] {
        local(async move {
            let bot = Bot::new(json!({ "locale": locale }));
            bot.bridge.denied.replace(refused(text));
            bot.ask("hello").await;
            assert_eq!((bot.bridge.turns(), bot.channel.texts()), (0, vec![expected.to_owned()]));
            let options = bot.channel.sent.borrow()[0].2.clone();
            assert_eq!(options, SendOptions { reply_to: Some("om_1".to_owned()), reply_in_thread: false });
            assert_eq!(bot.outcomes(), [json!({ "outcome": "failed" })]);
            assert!(bot.logged(json!({ "type": "turn.completed", "outcome": "denied" })));
        });
    }
}

#[test]
fn a_group_without_access_learns_how_to_get_it() {
    local(async {
        let bot = Bot::codex();
        bot.bridge.denied.replace(refused(None));
        assert!(bot.run(group_message("om_1", "帮我看一下")).await.unwrap());
        let text = bot.channel.texts().join("\n");
        assert!(bot.bridge.turns() == 0 && text.contains("/invite group") && text.contains("/group allow"), "{text}");
    });
}

/// Access is a matter of the chat, the session one of the topic.
#[test]
fn a_topic_has_its_own_session_in_the_access_of_its_chat() {
    local(async {
        let bot = Bot::codex();
        bot.bridge.steers.set(false);
        bot.says("private thread answer");
        let topic = IncomingMessage { thread_id: Some("omt_topic".to_owned()), ..message("om_1", "private side conversation") };
        let normalized = normalize_core_message(topic.clone(), false).unwrap();
        let (chat, conversation) = (stable_core_numeric_id(KEY), stable_core_numeric_id(&normalized.conversation_key));
        assert!(bot.run(topic).await.unwrap());
        let check = bot.bridge.checks.borrow()[0].clone();
        assert_eq!((check.chat_id, check.conversation_chat_id, check.conversation_key), (chat, Some(conversation), Some(normalized.conversation_key.clone())));
        let input = bot.bridge.input(0);
        assert_eq!((input.chat_id, input.conversation_key), (chat, Some(normalized.conversation_key)));
        assert!(bot.cards.borrow()[0].reply_in_thread);
    });
}

#[test]
fn a_stopped_task_does_not_start() {
    local(async {
        let bot = Bot::codex();
        let controller = AbortController::new();
        controller.abort();
        let input = IncomingMessage { teamwork_controller: Some(controller), bot_source: Some(json!({})), ..message("om_1", "work") };
        assert!(bot.run(input).await.unwrap());
        assert_eq!((bot.bridge.checks.borrow().len(), bot.outcomes(), bot.timeline().len()), (0, vec![json!({ "outcome": "cancelled" })], 0));
    });
}

/// A queued command never hands its card to a run card.
#[test]
fn the_queued_card_of_a_command_is_recalled() {
    local(async {
        let bot = Bot::codex();
        bot.runtime.queue_cards.set("om_1", QueueCard { message_id: "card_queued".to_owned(), handle: None, on_cancelled: None });
        bot.ask("/help").await;
        assert_eq!((bot.bridge.turns(), bot.channel.recalled.borrow().clone()), (0, vec!["card_queued".to_owned()]));
        assert!(bot.runtime.queue_cards.get("om_1").is_none());
        assert_eq!(bot.outcomes(), [json!({ "outcome": "completed" })]);
    });
}

#[test]
fn a_conversation_that_cannot_be_prepared_starts_nothing() {
    for deferred in [false, true] {
        local(async move {
            let bot = Bot::codex();
            let error = if deferred { receipt_deferred() } else { JsError::new("hub_unreachable") };
            bot.channel.prepared.replace(Some(Err(error)));
            bot.runtime.queue_cards.set("om_1", QueueCard { message_id: "card_queued".to_owned(), handle: None, on_cancelled: None });
            let error = bot.run(message("om_1", "hello")).await.unwrap_err();
            assert_eq!(error.is(RECEIPT_DEFERRED_ERROR), deferred);
            assert_eq!((bot.bridge.turns(), bot.channel.recalled.borrow().clone()), (0, vec!["card_queued".to_owned()]));
            let outcomes = if deferred { vec![] } else { vec![json!({ "outcome": "failed" })] };
            assert_eq!(bot.outcomes(), outcomes);
            let logged = json!({ "type": "turn.completed", "outcome": "error", "metadata": { "phase": "conversation-prepare" } });
            assert_eq!(bot.logged(logged), !deferred);
        });
    }
}

/// A Claude conversation that continues a session of the terminal, with the
/// folders its turns may run in.
struct Resumed {
    bot: Bot,
    saved: String,
    pinned: String,
    configured: String,
    managed: String,
}

impl Resumed {
    async fn new(engine: &str, configured: bool) -> Self {
        let mut bot = Bot::codex();
        let folder = |name: &str| bot.dir.path(name);
        let (saved, pinned, configured_folder, managed) = (folder("saved"), folder("pinned"), folder("configured"), folder("workspace"));
        for folder in [&pinned, &configured_folder, &managed] {
            std::fs::create_dir_all(folder).unwrap();
        }
        let config = if configured {
            json!({ "engine": engine, "locale": "en", "workspacePath": configured_folder })
        } else {
            json!({ "engine": engine, "locale": "en" })
        };
        bot.dir.write("config.json", config.to_string());
        bot.workspace_override = None;
        bot.says("done");
        let resumed = Self { saved, pinned, configured: configured_folder, managed, bot };
        resumed.sessions().upsert(resumed.record()).await.unwrap();
        resumed
    }

    fn sessions(&self) -> SessionStore {
        SessionStore::new(&self.bot.dir.path("session.json"))
    }

    fn record(&self) -> SessionRecord {
        let resume =
            ResumeState { session_id: "session-1".to_owned(), dir_name: "saved-project".to_owned(), workspace_path: self.saved.clone(), symlink_path: None };
        let mut record = session(KEY, "session-1");
        record.resume = Some(Some(resume));
        record.suspended_previous = Some(SuspendedConversationState { session_id: Some("session-0".to_owned()), resume: None });
        record
    }

    async fn send(&self, pinned: bool) {
        let workspace_override = pinned.then(|| self.pinned.clone());
        assert!(self.bot.run(IncomingMessage { workspace_override, ..message("om_1", "Continue the session") }).await.unwrap());
    }

    /// The folder of the only engine call since the last question.
    fn folder(&self) -> Option<String> {
        let inputs = self.bot.bridge.inputs.take();
        assert_eq!(inputs.len(), 1);
        inputs[0].workspace_override.clone()
    }

    fn unavailable(&self) -> bool {
        self.bot.bridge.turns() == 0 && self.bot.card.last().contains("choose a valid workspace folder")
    }

    async fn unchanged(&self) -> bool {
        let stored = self.sessions().find_by_conversation_key(KEY).await.unwrap().unwrap();
        let expected = self.record();
        (stored.codex_session_id, stored.resume, stored.suspended_previous) == (expected.codex_session_id, expected.resume, expected.suspended_previous)
    }
}

fn session(key: &str, id: &str) -> SessionRecord {
    SessionRecord {
        telegram_chat_id: stable_core_numeric_id(key),
        telegram_thread_id: None,
        conversation_key: Some(key.to_owned()),
        codex_session_id: id.to_owned(),
        status: SessionStatus::Idle,
        updated_at: time::now_iso(),
        resume: None,
        suspended_previous: None,
        history_generation: None,
        history_revision: None,
        history_fence: None,
        history_last_operation: None,
    }
}

#[test]
fn a_missing_folder_falls_back_until_it_returns() {
    local(async {
        let resumed = Resumed::new("claude", true).await;
        resumed.send(true).await;
        assert_eq!(resumed.folder(), Some(resumed.pinned.clone()));
        // Without a pinned folder the rule of the Bot counts.
        resumed.send(false).await;
        assert_eq!(resumed.folder(), Some(resumed.configured.clone()));
        std::fs::write(&resumed.saved, "not a directory").unwrap();
        resumed.send(true).await;
        assert_eq!(resumed.folder(), Some(resumed.pinned.clone()));
        std::fs::remove_file(&resumed.saved).unwrap();
        std::fs::create_dir(&resumed.saved).unwrap();
        resumed.send(true).await;
        assert_eq!(resumed.folder(), Some(resumed.saved.clone()));
        assert!(resumed.unchanged().await);
    });
}

#[test]
fn the_managed_folder_is_the_last_choice() {
    local(async {
        let resumed = Resumed::new("claude", false).await;
        // Preparing the turn creates it again.
        std::fs::remove_dir_all(&resumed.managed).unwrap();
        resumed.send(false).await;
        assert_eq!(resumed.folder(), Some(resumed.managed.clone()));
    });
}

#[test]
fn an_unavailable_fallback_is_reported_without_an_engine() {
    for pinned in [true, false] {
        local(async move {
            let resumed = Resumed::new("claude", true).await;
            std::fs::remove_dir_all(if pinned { &resumed.pinned } else { &resumed.configured }).unwrap();
            resumed.send(pinned).await;
            assert!(resumed.unavailable() && resumed.unchanged().await, "{}", resumed.bot.card.last());
        });
    }
}

#[test]
fn an_explicit_folder_wins_and_never_falls_back() {
    local(async {
        let mut resumed = Resumed::new("claude", true).await;
        std::fs::create_dir(&resumed.saved).unwrap();
        resumed.bot.workspace_override = Some(resumed.configured.clone());
        resumed.send(true).await;
        assert_eq!(resumed.folder(), Some(resumed.configured.clone()));
        resumed.bot.workspace_override = Some(resumed.bot.dir.path("explicit"));
        resumed.send(true).await;
        assert!(resumed.unavailable(), "{}", resumed.bot.card.last());
    });
}

#[test]
fn other_engines_keep_the_saved_folder_unchecked() {
    local(async {
        let resumed = Resumed::new("codex", true).await;
        resumed.send(true).await;
        assert_eq!(resumed.folder(), Some(resumed.saved.clone()));
    });
}

#[test]
fn an_interrupted_fallback_keeps_the_binding() {
    local(async {
        let resumed = Resumed::new("claude", true).await;
        resumed.bot.bridge.answers.borrow_mut().clear();
        resumed.bot.fails(JsError::new("Task was stopped by user"));
        resumed.send(true).await;
        assert_eq!((resumed.folder(), resumed.bot.card.last().as_str()), (Some(resumed.pinned.clone()), "interrupted"));
        assert!(resumed.unchanged().await);
    });
}

/// A group routes its message to the member's own conversation: that session's
/// folder counts, or the one the group gives it.
#[test]
fn a_group_turn_runs_in_the_folder_of_the_members_conversation() {
    for own_folder in [true, false] {
        local(async move {
            let resumed = Resumed::new("claude", true).await;
            let own = ResumeState { workspace_path: resumed.managed.clone(), ..resumed.record().resume.unwrap().unwrap() };
            let mut record = session(&build_core_conversation_key("member-chat", None), "session-2");
            record.resume = own_folder.then_some(Some(own));
            resumed.sessions().upsert(record).await.unwrap();
            let bound = BoundConversation { conversation_id: "member-chat".to_owned(), workspace_path: Some(resumed.pinned.clone()) };
            resumed.bot.channel.prepared.replace(Some(Ok(bound)));
            resumed.send(false).await;
            assert_eq!(resumed.folder().as_ref(), Some(if own_folder { &resumed.managed } else { &resumed.pinned }));
            assert!(resumed.unchanged().await);
        });
    }
}

#[test]
fn the_resume_state_of_older_versions_moves_to_its_conversation() {
    local(async {
        let bot = Bot::codex();
        let folder = bot.dir.path("external-workspace");
        let resume = json!({ "sessionId": "claude-session-1", "dirName": "-Users-example-projects", "workspacePath": folder });
        bot.dir.write("config.json", json!({ "engine": "codex", "resume": resume }).to_string());
        let sessions = SessionStore::new(&bot.dir.path("session.json"));
        sessions.upsert(session(KEY, "claude-session-1")).await.unwrap();
        bot.says("ok");
        bot.ask("continue").await;
        assert_eq!(bot.bridge.input(0).workspace_override, Some(folder.clone()));
        let stored = sessions.find_by_conversation_key(KEY).await.unwrap().unwrap();
        assert_eq!(stored.resume_state().map(|resume| resume.workspace_path.clone()), Some(folder));
        let config: Value = json::parse(&std::fs::read_to_string(bot.dir.path("config.json")).unwrap()).unwrap();
        assert_eq!(config, json!({ "engine": "codex" }));
    });
}

#[test]
fn a_ticket_or_a_configured_folder_names_the_workspace() {
    local(async {
        let bot = Bot::codex();
        bot.dir.write("config.json", json!({ "engine": "codex", "workspacePath": "/configured/folder" }).to_string());
        bot.says("ok");
        bot.ask("hello").await;
        assert!(bot.run(IncomingMessage { workspace_override: Some("/ticket/folder".to_owned()), ..message("om_2", "hello") }).await.unwrap());
        let folders: Vec<_> = bot.bridge.inputs.borrow().iter().map(|input| input.workspace_override.clone().unwrap()).collect();
        assert_eq!(folders, ["/configured/folder", "/ticket/folder"]);
    });
}
