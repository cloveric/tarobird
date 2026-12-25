//! What the App adds to the shared command and instruction code.
//!
//! The original carries this object through an `AsyncLocalStorage`; there is
//! one platform in this process, so `tb-gateway` installs it once at start with
//! `set_platform_policy`. The Feishu-only members (`checkGroupScope`,
//! `groupScopeWarning`, `scopeAuth`) are gone: the App never sets them, so
//! their callers always got "unknown", "" and false.
use std::cell::RefCell;
use std::rc::Rc;

use tb_engine_api::{Engine, Locale};
use tb_js::promise::LocalFuture;
use tb_js::{JsError, Res};

/// `LarkAgentInstructionContext`
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentInstructionContext {
    Chat,
    Card,
    Comment,
    Cron,
    Bus,
    Meeting,
}

/// `LarkAgentInstructionOptions` of `src/core/agent-instructions.ts`
#[derive(Clone, Debug, Default)]
pub struct AgentInstructionOptions {
    pub engine: Option<Engine>,
    pub claude_chrome: Option<bool>,
    pub timezone: Option<String>,
    pub context: Option<AgentInstructionContext>,
}

pub struct GroupModeRequest {
    pub state_dir: String,
    pub chat_id: Option<String>,
    pub group: bool,
    pub action: String,
    pub locale: Locale,
    pub default_mention: Option<bool>,
}

/// Members default to what the original answers when one is missing.
pub trait PlatformPolicy {
    fn instructions(&self, _options: &AgentInstructionOptions) -> String {
        String::new()
    }
    fn group_mode(&self, _request: GroupModeRequest) -> LocalFuture<'static, Res<String>> {
        Box::pin(async { Err(JsError::new("platform_group_policy_unavailable")) })
    }
    fn requires_mention(&self, _state_dir: &str, _chat_id: &str, default_mention: Option<bool>) -> LocalFuture<'static, Res<bool>> {
        Box::pin(async move { Ok(default_mention != Some(false)) })
    }
    fn native_command_help(&self, _command: &str, _locale: Locale) -> Option<String> {
        None
    }
    fn help(&self, _engine: &str, _locale: Locale, _supports_restart: Option<bool>) -> String {
        String::new()
    }
}

struct Empty;
impl PlatformPolicy for Empty {}

thread_local!(static CURRENT: RefCell<Rc<dyn PlatformPolicy>> = RefCell::new(Rc::new(Empty)));

pub fn set_platform_policy(policy: Rc<dyn PlatformPolicy>) {
    CURRENT.with(|current| *current.borrow_mut() = policy);
}

pub fn platform_policy() -> Rc<dyn PlatformPolicy> {
    CURRENT.with(|current| current.borrow().clone())
}

pub fn apply_gateway_group_mode(request: GroupModeRequest) -> LocalFuture<'static, Res<String>> {
    platform_policy().group_mode(request)
}

pub fn gateway_requires_mention(state_dir: &str, chat_id: &str, default_mention: Option<bool>) -> LocalFuture<'static, Res<bool>> {
    platform_policy().requires_mention(state_dir, chat_id, default_mention)
}

pub fn gateway_native_command_help(command: &str, locale: Locale) -> Option<String> {
    platform_policy().native_command_help(command, locale)
}

pub fn render_gateway_help(engine: &str, locale: Locale, supports_restart: Option<bool>) -> String {
    platform_policy().help(engine, locale, supports_restart)
}
