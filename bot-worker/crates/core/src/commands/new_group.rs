//! `/newgroup` and `/newtopic`. Creating a Feishu chat needs a Feishu channel;
//! for the App `createChat` always failed, so only the usage and that failure
//! are left of it.
use tb_delivery::redaction::redact_core_error_detail;
use tb_engine_api::Locale;
use tb_js::{JsError, Res};
use tb_locale::host_t;
use tb_media::message_normalizer::NormalizedBridgeMessage;

use super::CommandInput;
use super::parse::NewGroupCommand;
use super::reply::send_command_markdown;

pub(super) async fn handle_core_new_group_command(input: &CommandInput, normalized: &NormalizedBridgeMessage, command: NewGroupCommand, locale: Locale) -> Res {
    let answer = match command {
        NewGroupCommand::MissingName => host_t!(
            locale,
            "**创建飞书会话**\n\n用法：\n- `/newgroup <名称>`：创建普通飞书群\n- `/newgroup topic <名称>` 或 `/newtopic <名称>`：创建飞书话题群\n\n默认用实例 bot 创建并拉入发起人；显式用户 OAuth 模式则由 OAuth 用户创建。两条路径都会确保实例 bot 入群并自动授权；用户权限仍会校验，默认仍需 @bot。"
        ),
        NewGroupCommand::Create { .. } => host_t!(
            locale,
            "创建飞书群失败：{0}\n\n请检查应用是否已开通 im:chat / im:chat:create，并重新运行 lark provision。如果配置为用户身份建群，还需要 im:chat:create_by_user。",
            redact_core_error_detail(&JsError::new("gateway_native_operation_required"))
        ),
    };
    send_command_markdown(input, normalized, "/newgroup", &answer).await
}
