//! `src/gateway/platform-profile.ts`: what the App adds to the commands and
//! instructions of the core. The original carries it through every call; here
//! the worker connects it once.
use std::rc::Rc;

use tb_engine_api::Locale;
use tb_js::Res;
use tb_js::promise::LocalFuture;
use tb_media::platform_policy::{AgentInstructionOptions, GroupModeRequest, PlatformPolicy, set_platform_policy};

use crate::agent_instructions::{AppInstructionOptions, app_agent_instructions};
use crate::commands::{apply_gateway_group_mode, gateway_native_command_help, render_gateway_help};
use crate::group_mode::gateway_requires_mention;

struct AppPolicy;

impl PlatformPolicy for AppPolicy {
    fn instructions(&self, options: &AgentInstructionOptions) -> String {
        app_agent_instructions(&AppInstructionOptions::from(options))
    }

    fn group_mode(&self, request: GroupModeRequest) -> LocalFuture<'static, Res<String>> {
        Box::pin(async move {
            let GroupModeRequest { state_dir, chat_id, group, action, locale, default_mention } = request;
            apply_gateway_group_mode(&state_dir, chat_id.as_deref(), group, &action, locale, default_mention != Some(false)).await
        })
    }

    fn requires_mention(&self, state_dir: &str, chat_id: &str, default_mention: Option<bool>) -> LocalFuture<'static, Res<bool>> {
        let (state_dir, chat_id) = (state_dir.to_owned(), chat_id.to_owned());
        Box::pin(async move { gateway_requires_mention(&state_dir, &chat_id, default_mention != Some(false)).await })
    }

    fn native_command_help(&self, command: &str, locale: Locale) -> Option<String> {
        gateway_native_command_help(command, locale)
    }

    fn help(&self, engine: &str, locale: Locale, supports_restart: Option<bool>) -> String {
        render_gateway_help(engine, locale, supports_restart)
    }
}

pub fn connect() {
    set_platform_policy(Rc::new(AppPolicy));
}
