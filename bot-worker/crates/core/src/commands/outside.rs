//! What commands reach beyond the state folder of the Bot and their own code:
//! the environment of the process, the sessions other programs left in the home
//! folder, the `/config` card (it reads the settings of Codex) and the commands
//! for other Bots. Tests never see the real environment, sessions or card; the
//! rest is real until a test scripts it, for the tests of other modules run here.
use std::rc::Rc;

use tb_engine_kit::Env;

use crate::shared::session_commands::LocalSessions;

#[cfg(not(test))]
pub(super) fn env() -> Env {
    Env::current()
}

#[cfg(not(test))]
pub(super) fn local_sessions() -> Rc<dyn LocalSessions> {
    Rc::new(crate::shared::session_commands::HomeSessions)
}

#[cfg(not(test))]
pub(super) use tb_bus::bus::{handle_core_board_command, handle_core_delegation_command, handle_core_mini_bus_command};
#[cfg(not(test))]
pub(super) use tb_cards::config_card::render_core_config_card;

#[cfg(test)]
pub(super) use self::scripted::{
    env, handle_core_board_command, handle_core_delegation_command, handle_core_mini_bus_command, local_sessions, render_core_config_card,
};

#[cfg(test)]
pub(super) mod scripted {
    use std::cell::RefCell;

    use tb_bus::bus::{self, BusCommandInput};
    use tb_cards::config_card::ConfigCardContext;
    use tb_js::promise::LocalFuture;
    use tb_js::{Res, Value, json, obj};
    use tb_media::message_normalizer::NormalizedBridgeMessage;
    use tb_media::session_scanner::ScannedSession;

    use super::{Env, LocalSessions, Rc};

    /// No sessions, until a test says otherwise.
    struct Nothing;

    impl LocalSessions for Nothing {
        fn recent_claude(&self, _hours: f64) -> LocalFuture<'static, Res<Vec<ScannedSession>>> {
            Box::pin(async { Ok(Vec::new()) })
        }
        fn find_claude(&self, _session_id: &str) -> LocalFuture<'static, Res<Option<ScannedSession>>> {
            Box::pin(async { Ok(None) })
        }
        fn recent_antigravity(&self, _hours: f64) -> LocalFuture<'static, Res<Vec<ScannedSession>>> {
            Box::pin(async { Ok(Vec::new()) })
        }
    }

    /// Whether the command of this kind takes the text.
    type Team = Rc<dyn Fn(&'static str, &str) -> bool>;

    thread_local! {
        static TEAM: RefCell<Option<Team>> = const { RefCell::new(None) };
        // Without `CODEX_HOME` the real `~/.codex` of whoever runs the tests would be read.
        static ENV: RefCell<Env> = RefCell::new(Env::from_iter([("CODEX_HOME", "/nonexistent/codex-home")]));
        static SESSIONS: RefCell<Rc<dyn LocalSessions>> = RefCell::new(Rc::new(Nothing));
    }

    pub(in crate::commands) fn env() -> Env {
        ENV.with_borrow(Clone::clone)
    }

    pub(in crate::commands) fn local_sessions() -> Rc<dyn LocalSessions> {
        SESSIONS.with_borrow(Clone::clone)
    }

    pub(in crate::commands) fn set_env(env: Env) {
        ENV.set(env);
    }

    pub(in crate::commands) fn set_local_sessions(sessions: Rc<dyn LocalSessions>) {
        SESSIONS.set(sessions);
    }

    pub(in crate::commands) fn set_team(team: Team) {
        TEAM.set(Some(team));
    }

    fn team(kind: &'static str, text: &str) -> Option<bool> {
        TEAM.with_borrow(Clone::clone).map(|team| team(kind, text))
    }

    pub(in crate::commands) async fn handle_core_board_command(input: BusCommandInput, normalized: &NormalizedBridgeMessage, text: &str) -> Res<bool> {
        match team("board", text) {
            Some(taken) => Ok(taken),
            None => bus::handle_core_board_command(input, normalized, text).await,
        }
    }

    pub(in crate::commands) async fn handle_core_mini_bus_command(input: BusCommandInput, normalized: &NormalizedBridgeMessage, text: &str) -> Res<bool> {
        match team("mini", text) {
            Some(taken) => Ok(taken),
            None => bus::handle_core_mini_bus_command(input, normalized, text).await,
        }
    }

    pub(in crate::commands) async fn handle_core_delegation_command(input: BusCommandInput, normalized: &NormalizedBridgeMessage, text: &str) -> Res<bool> {
        match team("delegation", text) {
            Some(taken) => Ok(taken),
            None => bus::handle_core_delegation_command(input, normalized, text).await,
        }
    }

    /// Only says what it was given.
    pub(in crate::commands) async fn render_core_config_card(input: ConfigCardContext) -> Res<Value> {
        let input = obj! {
            "conversationKey": input.conversation_key, "bridgeChatType": input.bridge_chat_type.as_str(), "larkChatId": input.lark_chat_id,
            "bridgeChatId": input.bridge_chat_id, "replyInThread": input.reply_in_thread, "locale": input.locale.as_str(),
            "requireMentionInGroup" ?: input.require_mention_in_group, "notice" ?: input.notice,
        };
        Ok(json!({ "config": input }))
    }
}
