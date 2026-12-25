//! `/group`, `/invite` and `/remove`. They reach the App only through `/q`.
//! The check of the Feishu scope `im:message.group_msg` is gone: the App has no
//! Feishu app, so it always answered "unknown" and stayed silent.
use tb_cards::group_mode_store::CoreGroupModeStore;
use tb_config::instance_config::{ConfigFile, GroupModeConfig, load_instance_config, update_instance_config};
use tb_delivery::delivery::{reply_to_message, send_core_markdown};
use tb_engine_api::Locale;
use tb_js::json::ValueExt;
use tb_js::path::join;
use tb_js::string::{is_space, trim};
use tb_js::{Res, Value, json, obj};
use tb_locale::host_t;
use tb_media::message_normalizer::{BridgeChatType, NormalizedBridgeMessage, stable_core_numeric_id};
use tb_state::access_store::AccessStore;

use super::CommandInput;
use super::reply::note_command;

/// The word with this index, in lower case.
fn word(text: &str, index: usize) -> Option<String> {
    trim(text).split(is_space).filter(|word| !word.is_empty()).nth(index).map(str::to_lowercase)
}

pub(super) async fn handle_core_invite_remove_command(input: &CommandInput, normalized: &NormalizedBridgeMessage, text: &str, locale: Locale) -> Res {
    let remove = word(text, 0).as_deref() == Some("/remove");
    let detail = if remove { "/remove" } else { "/invite" };
    let target = word(text, 1).unwrap_or_else(|| "group".to_owned());
    let (answer, outcome, metadata) = if target == "group" {
        let command = if remove { "/group deny" } else { "/group allow" };
        (render_and_apply_core_group_command(input, normalized, command, locale).await?, "success", json!({ "target": "group" }))
    } else if target != "user" {
        let usage = if remove { "用法：`/remove group` 或 `/remove user @某人`。" } else { "用法：`/invite group` 或 `/invite user @某人`。" };
        (host_t!(locale, usage), "error", json!({ "reason": "unsupported-target", "target": target }))
    } else if let Some((label, user_id)) = extract_first_core_mention_target(&normalized.mentions) {
        let access = AccessStore::new(&join(&[&input.state_dir, "access.json"]));
        let key = if remove {
            access.revoke_user(user_id).await?;
            "已移除用户 {0} ({1})。"
        } else {
            access.allow_user(user_id).await?;
            "已邀请用户 {0} ({1})。"
        };
        (host_t!(locale, key, label, user_id), "success", json!({ "target": "user", "userId": user_id }))
    } else {
        let missing = if remove { "请 @ 要移除的用户：`/remove user @某人`。" } else { "请 @ 要邀请的用户：`/invite user @某人`。" };
        (host_t!(locale, missing), "error", json!({ "reason": "missing-user-mention" }))
    };
    send_core_markdown(&input.channel, &normalized.chat_id, &answer, reply_to_message(normalized)).await?;
    note_command(input, normalized, detail, outcome, metadata).await;
    Ok(())
}

fn first_text<'a>(record: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter().filter_map(|key| record.str_prop(key)).map(trim).find(|text| !text.is_empty())
}

/// The name and the number of the first person mentioned.
fn extract_first_core_mention_target(mentions: &[Value]) -> Option<(String, i64)> {
    mentions.iter().find_map(|mention| {
        // The SDK includes the bot itself in mentions for commands such as
        // `@Bot /remove user @Alice`. Never treat that routing mention as the user
        // target, otherwise the command reports success while Alice remains allowed.
        if mention.bool_prop("isBot") == Some(true) || mention.bool_prop("is_bot") == Some(true) {
            return None;
        }
        let id = mention.prop("id").and_then(|id| first_text(id, &["openId", "open_id", "userId", "user_id", "id"]));
        let id = id.or_else(|| first_text(mention, &["openId", "open_id", "userId", "user_id", "key"]))?;
        let label = first_text(mention, &["name", "nameCn", "name_cn", "nameEn", "name_en", "text"]).unwrap_or(id);
        Some((label.to_owned(), stable_core_numeric_id(&format!("user:{id}"))))
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GroupAction {
    Status,
    Allow,
    Deny,
    On,
    Off,
    All,
    At,
    Unknown,
}

impl GroupAction {
    fn parse(text: &str) -> Self {
        match word(text, 1).as_deref() {
            None | Some("status") => Self::Status,
            Some("allow" | "add") => Self::Allow,
            Some("deny" | "remove" | "rm") => Self::Deny,
            Some("on" | "enable") => Self::On,
            Some("off" | "disable") => Self::Off,
            Some("all" | "listen-all") => Self::All,
            Some("at" | "mention" | "mentions" | "listen-mentions") => Self::At,
            Some(_) => Self::Unknown,
        }
    }
}

pub(super) async fn render_and_apply_core_group_command(input: &CommandInput, normalized: &NormalizedBridgeMessage, text: &str, locale: Locale) -> Res<String> {
    use GroupAction::*;
    let action = GroupAction::parse(text);
    let store = CoreGroupModeStore::new(&input.state_dir);
    let is_group = normalized.bridge_chat_type == BridgeChatType::Group;
    let (access_id, chat_id) = (normalized.bridge_access_chat_id, normalized.bridge_chat_id);
    let is_current = move |id: &i64| *id == access_id || *id == chat_id;
    match action {
        Allow if is_group => update_core_group_mode(&input.state_dir, move |mode| allow_core_group(mode, access_id)).await?,
        Deny if is_group => {
            update_core_group_mode(&input.state_dir, move |mode| {
                mode.allowed_chat_ids.retain(|id| !is_current(id));
                mode.listen_all_chat_ids.retain(|id| !is_current(id));
            })
            .await?;
            store.set_listen_all(&normalized.chat_id, false).await?;
        }
        On => update_core_group_mode(&input.state_dir, |mode| mode.enabled = true).await?,
        Off => {
            update_core_group_mode(&input.state_dir, |mode| {
                mode.enabled = false;
                mode.listen_all_chat_ids.clear();
            })
            .await?;
            store.clear_listen_all().await?;
        }
        All if is_group => {
            update_core_group_mode(&input.state_dir, move |mode| {
                allow_core_group(mode, access_id);
                if !mode.listen_all_chat_ids.contains(&access_id) {
                    mode.listen_all_chat_ids.push(access_id);
                }
            })
            .await?;
            store.set_listen_all(&normalized.chat_id, true).await?;
        }
        At if is_group => {
            update_core_group_mode(&input.state_dir, move |mode| {
                allow_core_group(mode, access_id);
                mode.listen_all_chat_ids.retain(|id| !is_current(id));
            })
            .await?;
            store.set_listen_all(&normalized.chat_id, false).await?;
        }
        _ => {}
    }
    let stored_listen_all = is_group && store.is_listen_all(&normalized.chat_id).await?;
    let listen_all_count = store.count_listen_all().await?;
    let mode = load_instance_config(&input.state_dir).await.group_mode;
    let group = is_group.then(|| mode.allowed_chat_ids.iter().any(is_current));
    let listen_all = is_group && mode.enabled && (stored_listen_all || mode.listen_all_chat_ids.iter().any(is_current));
    let requires_mention = !mode.enabled || (input.require_mention_in_group != Some(false) && !listen_all);
    let status = render_core_group_mode_status(&mode, group, access_id, requires_mention, listen_all_count, locale);
    Ok(match (action, is_group) {
        (Status, _) => status,
        (All, true) => host_t!(locale, "{0}\n\n当前飞书群已切到：监听所有普通消息。", status),
        (All, false) => host_t!(locale, "{0}\n\n请在要开启全量监听的飞书群里发送 /group all。", status),
        (At, true) => host_t!(locale, "{0}\n\n当前飞书群已切到：只响应 @bot / mention。", status),
        (At, false) => host_t!(locale, "{0}\n\n请在要恢复 @bot 模式的飞书群里发送 /group at。", status),
        (Allow, true) => host_t!(locale, "{0}\n\n已允许当前飞书群 ({1})。群内仍只有已授权用户可使用。", status, access_id),
        (Allow, false) => host_t!(locale, "{0}\n\n请在要启用的飞书群里发送 /group allow。", status),
        (Deny, true) => host_t!(locale, "{0}\n\n已移除当前飞书群 ({1})。", status, access_id),
        (Deny, false) => host_t!(locale, "{0}\n\n请在要移除的飞书群里发送 /group deny。", status),
        (On, _) => host_t!(locale, "{0}\n\nLark 群聊模式已开启。", status),
        (Off, _) => host_t!(locale, "{0}\n\nLark 群聊模式已关闭。", status),
        (Unknown, _) => host_t!(locale, "{0}\n\nLark 支持 `/group status|allow|deny|on|off|all|at`。", status),
    })
}

/// `group`: whether this group is allowed; `None` outside a group.
fn render_core_group_mode_status(
    mode: &GroupModeConfig,
    group: Option<bool>,
    chat_id: i64,
    requires_mention: bool,
    listen_all_count: usize,
    locale: Locale,
) -> String {
    let mut lines = vec![
        host_t!(locale, "**Lark 群聊模式**"),
        String::new(),
        host_t!(locale, "- 群聊模式：{0}", host_t!(locale, if mode.enabled { "开启" } else { "关闭" })),
    ];
    if let Some(allowed) = group {
        lines.push(host_t!(locale, "- 当前群：{0} ({1})", host_t!(locale, if allowed { "已允许" } else { "未允许" }), chat_id));
    }
    let trigger = host_t!(locale, if requires_mention { "需要 @bot / mention" } else { "接受普通群消息" });
    lines.extend([
        host_t!(locale, "- 当前触发：{0}", trigger),
        host_t!(locale, "- 已允许的 Lark 群数：{0}", mode.allowed_chat_ids.len()),
        host_t!(locale, "- 正在监听普通消息的 Lark 群数：{0}", listen_all_count),
        host_t!(locale, "- 访问控制：授权用户可在 Lark 群内使用 `/group allow|deny`；CLI 侧仍用 `lark access` 管理用户/私聊。"),
        host_t!(locale, "- 全局默认：`LARK_REQUIRE_MENTION_IN_GROUP=1` 时需要 @bot，除非当前群使用 `/group all`。"),
        host_t!(
            locale,
            "- 平台要求：`/group all` 还需要飞书/Lark 应用权限 `im:message` 和 `im:message.group_msg`；普通群消息仍收不到时，请运行 `lark doctor` 检查。"
        ),
    ]);
    lines.join("\n")
}

async fn update_core_group_mode(state_dir: &str, change: impl FnOnce(&mut GroupModeConfig) + 'static) -> Res {
    update_instance_config(state_dir, move |config| {
        let mut mode = normalize_core_group_mode(current_core_group_mode(config));
        change(&mut mode);
        let mode = normalize_core_group_mode(mode);
        let stored = obj! { "enabled": mode.enabled, "allowedChatIds": mode.allowed_chat_ids, "listenAllChatIds": mode.listen_all_chat_ids };
        config.insert("groupMode".to_owned(), stored);
        Ok(())
    })
    .await
}

fn current_core_group_mode(config: &ConfigFile) -> GroupModeConfig {
    let stored = config.get("groupMode").cloned().unwrap_or_default();
    let ids = |key: &str| stored.arr_prop(key).into_iter().flatten().filter_map(whole_number).collect();
    GroupModeConfig {
        enabled: stored.bool_prop("enabled") != Some(false),
        allowed_chat_ids: ids("allowedChatIds"),
        listen_all_chat_ids: ids("listenAllChatIds"),
    }
}

/// `Number.isInteger(value)`
fn whole_number(value: &Value) -> Option<i64> {
    value.as_i64().or_else(|| value.as_f64().filter(|number| number.fract() == 0.0 && number.abs() < 9.2e18).map(|number| number as i64))
}

fn normalize_core_group_mode(mode: GroupModeConfig) -> GroupModeConfig {
    let unique = |ids: Vec<i64>| {
        let mut kept: Vec<i64> = Vec::new();
        for id in ids {
            if !kept.contains(&id) {
                kept.push(id);
            }
        }
        kept
    };
    let listen_all_chat_ids = if mode.enabled { unique(mode.listen_all_chat_ids) } else { Vec::new() };
    GroupModeConfig { enabled: mode.enabled, allowed_chat_ids: unique(mode.allowed_chat_ids), listen_all_chat_ids }
}

fn allow_core_group(mode: &mut GroupModeConfig, chat_id: i64) {
    mode.enabled = true;
    if !mode.allowed_chat_ids.contains(&chat_id) {
        mode.allowed_chat_ids.push(chat_id);
    }
}
