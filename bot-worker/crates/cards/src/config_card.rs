//! `src/core/config-card.ts`: the `/config` panel and what its buttons do.
use tb_config::engine_settings_display::{render_engine_effort_setting, render_engine_model_setting};
use tb_config::instance_config::{
    InstanceConfig, apply_engine_selection, load_instance_config, resolve_instance_workspace_path, update_instance_approval_mode, update_instance_config,
};
use tb_engine_api::{Engine, Locale, SpeedTier};
use tb_engine_kit::env::Env;
use tb_engine_kit::user_defaults::load_codex_user_defaults;
use tb_js::json::ValueExt;
use tb_js::path::join;
use tb_js::string::trim;
use tb_js::{Map, Res, Value, re};
use tb_locale::core_locale::read_raw_core_config;
use tb_locale::{host_t, is_chinese_locale};
use tb_media::message_normalizer::BridgeChatType;
use tb_media::platform_policy::{GroupModeRequest, apply_gateway_group_mode, gateway_requires_mention};
use tb_protocol::approval_mode::{ApprovalMode, render_approval_mode_status, resolve_approval_mode_for_engine};
use tb_protocol::speed::normalize_codex_service_tier;
use tb_state::session_store::SessionStore;

use crate::elements::{PADDING, callback, markdown, node, plain_text, vertical_body};
use crate::known_chats::CoreKnownChatStore;
use crate::speed_settings;

/// In the order of the buttons, with the label. Pi and omp come last and are
/// not offered to a Superagent Bot.
const ENGINES: [(Engine, &str); 8] = [
    (Engine::Codex, "Codex"),
    (Engine::Claude, "Claude"),
    (Engine::Kimi, "Kimi"),
    (Engine::Deepseek, "DeepSeek Harness"),
    (Engine::Antigravity, "Antigravity"),
    (Engine::Opencode, "OpenCode"),
    (Engine::Pi, "Pi"),
    (Engine::Omp, "omp"),
];

const LOCALES: [(Locale, &str); 3] = [(Locale::Zh, "中文"), (Locale::En, "English"), (Locale::Ja, "日本語")];

fn offered_engines(dispatcher: bool) -> impl Iterator<Item = (Engine, &'static str)> {
    ENGINES.into_iter().filter(move |(engine, _)| !dispatcher || !matches!(engine, Engine::Pi | Engine::Omp))
}

/// These engines have no sandbox, so there is nothing between asking and
/// unrestricted.
fn has_full_auto(engine: Engine) -> bool {
    !matches!(engine, Engine::Pi | Engine::Omp | Engine::Opencode | Engine::CustomAcp)
}

#[derive(Clone, Debug)]
pub struct ConfigCardContext {
    pub state_dir: String,
    pub conversation_key: String,
    pub bridge_chat_type: BridgeChatType,
    pub lark_chat_id: String,
    pub bridge_chat_id: i64,
    pub reply_in_thread: bool,
    pub locale: Locale,
    pub require_mention_in_group: Option<bool>,
    /// What the last action changed.
    pub notice: Option<String>,
}

pub fn is_core_config_command(text: &str) -> bool {
    re!(r"^\/config(?:\s|$)", "i").test(trim(text))
}

pub fn is_core_config_card_action_value(value: &Map<String, Value>) -> bool {
    let text = |key: &str| value.get(key).and_then(Value::as_str);
    text("cctb_lark") == Some("config")
        && text("conversationKey").is_some()
        && matches!(text("action"), Some("engine" | "fast" | "yolo" | "locale" | "group" | "refresh" | "submit"))
}

pub async fn render_core_config_card(input: ConfigCardContext) -> Res<Value> {
    let locale = input.locale;
    let cfg = load_instance_config(&input.state_dir).await;
    let raw = read_raw_core_config(&input.state_dir).await;
    let kimi_acknowledged = raw.get("kimiAutoNeverAskAcknowledged") == Some(&Value::Bool(true));
    let approval_mode = resolve_approval_mode_for_engine(cfg.engine.as_str(), raw.get("approvalMode"), kimi_acknowledged);
    let group = input.bridge_chat_type == BridgeChatType::Group;
    let listen_all = group && !gateway_requires_mention(&input.state_dir, &input.lark_chat_id, Some(input.require_mention_in_group != Some(false))).await?;
    let known_chat = CoreKnownChatStore::new(&input.state_dir).get(&input.conversation_key).await.ok().flatten();
    let codex_defaults = if cfg.engine == Engine::Codex { Some(load_codex_user_defaults(&Env::current()).await) } else { None };
    let title = host_t!(locale, "TaroBird 配置面板");
    let approval_text = match approval_mode {
        _ if cfg.engine == Engine::Kimi => render_approval_mode_status("kimi", raw.get("approvalMode"), locale, kimi_acknowledged),
        ApprovalMode::Bypass => "unsafe/bypass".to_owned(),
        ApprovalMode::FullAuto => "full-auto".to_owned(),
        ApprovalMode::Normal => host_t!(locale, "普通审批"),
    };
    let tier = codex_tier(&cfg, codex_defaults.as_ref().and_then(|defaults| defaults.service_tier.as_deref()));
    let fast_on = if cfg.engine == Engine::Claude { cfg.claude_fast_mode == Some(true) } else { matches!(tier, SpeedTier::Priority | SpeedTier::Ultrafast) };
    let fast_mode = match cfg.engine {
        Engine::Claude => Some("Claude Fast Mode"),
        Engine::Codex => Some("Codex Fast Mode"),
        _ => None,
    };
    let fast_summary = match tier {
        SpeedTier::Ultrafast => "Ultrafast".to_owned(),
        SpeedTier::Flex => "Flex".to_owned(),
        _ => host_t!(locale, if fast_on { "开启" } else { "关闭" }),
    };
    let model = render_engine_model_setting(cfg.engine, cfg.model.as_deref(), codex_defaults.as_ref(), locale);
    let effort = render_engine_effort_setting(cfg.engine, cfg.effort.map(|effort| effort.as_str()), codex_defaults.as_ref(), locale);
    let workspace = resolve_instance_workspace_path(&cfg).map_or_else(|| join(&[&input.state_dir, "workspace"]), str::to_owned);
    let group_text = if !group {
        host_t!(locale, "私聊")
    } else {
        format!("{}; {}", host_t!(locale, "已允许"), host_t!(locale, if listen_all { "监听普通消息" } else { "需要 @bot" }))
    };

    let mut summary = vec![format!("**{title}**"), String::new()];
    if let Some(notice) = input.notice.as_deref().filter(|notice| !notice.is_empty()) {
        summary.push(format!("**{}** {notice}", host_t!(locale, "已更新：")));
    }
    let chat = known_chat.map_or_else(|| input.lark_chat_id.clone(), |chat| chat.label);
    for (label, value) in [
        (host_t!(locale, "聊天"), chat),
        (host_t!(locale, "引擎"), cfg.engine.as_str().to_owned()),
        (host_t!(locale, "模型"), model),
        (host_t!(locale, "推理强度"), effort),
        (fast_mode.unwrap_or_default().to_owned(), fast_summary),
        ("YOLO".to_owned(), approval_text),
        (host_t!(locale, "语言"), locale.as_str().to_owned()),
        (host_t!(locale, "访问"), host_t!(locale, "Hub 已配对设备与会话成员")),
        (host_t!(locale, "工作区"), workspace),
        (host_t!(locale, "群聊"), group_text),
    ] {
        if !label.is_empty() {
            summary.push(format!("- {label}: {value}"));
        }
    }

    let choice = |label: &str, action: &str, value: &str, selected: bool, kind: &str| {
        let label = if selected { format!("✓ {label}") } else { label.to_owned() };
        button(label, if selected { kind } else { "default" }, action, value, &input)
    };
    let engines = offered_engines(cfg.is_dispatcher).map(|(engine, label)| choice(label, "engine", engine.as_str(), engine == cfg.engine, "primary"));
    let speeds = [("Fast 开", "on", true), ("Fast 关", "off", false)];
    let speeds = speeds.map(|(label, value, on)| choice(&host_t!(locale, label), "fast", value, on == fast_on, "primary"));
    let mut approvals = Vec::with_capacity(3);
    if has_full_auto(cfg.engine) {
        approvals.push(choice(&host_t!(locale, "YOLO 开"), "yolo", "on", approval_mode == ApprovalMode::FullAuto, "primary"));
    }
    approvals.push(choice(&host_t!(locale, "YOLO 关"), "yolo", "off", approval_mode == ApprovalMode::Normal, "primary"));
    approvals.push(choice("Unsafe", "yolo", "unsafe", approval_mode == ApprovalMode::Bypass, "danger"));
    let locales = LOCALES.map(|(code, label)| choice(label, "locale", code.as_str(), code == locale, "primary"));

    let mut elements = vec![markdown(summary.join("\n")), config_form(&input, &cfg, approval_mode), section(host_t!(locale, "引擎"), engines.collect())];
    if fast_mode.is_some() {
        elements.push(section(host_t!(locale, "速度"), speeds.into()));
    }
    elements.extend([
        section(host_t!(locale, "审批"), approvals),
        section(host_t!(locale, "语言区块"), locales.into()),
        markdown(host_t!(locale, "设备权限在「设置 → 设备管理」中设置。")),
    ]);
    if group {
        let modes = [("全量监听", "all", listen_all), ("仅 @", "at", !listen_all)];
        let modes = modes.map(|(label, value, selected)| choice(&host_t!(locale, label), "group", value, selected, "primary"));
        elements.push(section(host_t!(locale, "群聊模式"), modes.into()));
    }
    elements.push(section(host_t!(locale, "工具"), vec![button(host_t!(locale, "刷新"), "default", "refresh", "now", &input)]));
    Ok(node! {
        "schema": "2.0",
        "config": node! { "update_multi": true, "summary": node! { "content": title } },
        "body": vertical_body(PADDING, elements),
    })
}

/// The speed Codex really uses: the Bot's own setting, else the one of the
/// user's Codex configuration.
fn codex_tier(cfg: &InstanceConfig, inherited: Option<&str>) -> SpeedTier {
    if cfg.engine != Engine::Codex {
        return SpeedTier::Default;
    }
    normalized_tier(cfg.codex_service_tier.map_or(inherited, |tier| Some(tier.as_str()))).unwrap_or(SpeedTier::Default)
}

fn normalized_tier(tier: Option<&str>) -> Option<SpeedTier> {
    normalize_codex_service_tier(tier.map(Value::from).as_ref())
}

/// Carries out a button or the form and says what changed. `form_value` is
/// what the form submitted, empty for a button.
///
/// The original also takes the Feishu app of the Bot, to warn when a group
/// permission is missing there.
pub async fn apply_core_config_card_action(state_dir: &str, value: &Map<String, Value>, locale: Locale, form_value: &Map<String, Value>) -> Res<String> {
    let choice = value.get("value").and_then(Value::as_str);
    match value.get("action").and_then(Value::as_str) {
        Some("submit") => apply_submit(state_dir, value, form_value, locale).await,
        Some("refresh") => Ok(host_t!(locale, "已刷新。")),
        Some("engine") => apply_engine(state_dir, choice, locale).await,
        Some("fast") => apply_fast(state_dir, choice, locale).await,
        Some("yolo") => apply_yolo(state_dir, choice, locale).await,
        Some("locale") => apply_locale(state_dir, choice, locale).await,
        Some("group") => apply_group(state_dir, value, choice, locale).await,
        _ => Ok(host_t!(locale, "不支持的配置操作。")),
    }
}

async fn apply_submit(state_dir: &str, value: &Map<String, Value>, form_value: &Map<String, Value>, locale: Locale) -> Res<String> {
    // An empty submit would otherwise fall through to a misleading "nothing
    // changed".
    if form_value.is_empty() {
        return Ok(host_t!(locale, "没有收到表单值。"));
    }
    let picked = |key: &str| {
        let value = form_value.get(key)?;
        value.as_str().or_else(|| value.str_prop("value")).filter(|text| !text.is_empty())
    };
    let (engine, fast) = (picked("engine"), picked("fast"));
    let notice_locale = picked("locale").and_then(Locale::from_name).unwrap_or(locale);
    let mut notices = Vec::new();
    if engine.is_some() {
        notices.push(apply_engine(state_dir, engine, notice_locale).await?);
    }
    // Only apply form-submitted `fast` when the card carries the versioned `fast_keep_v1`
    // marker (where `fast` defaults to `"keep"`). Historical pre-upgrade `/config` cards
    // prefilled `fast` as `"off"`/`"on"` with no `"keep"` option, so submitting unrelated
    // fields (e.g. locale or approval) from an old card must never overwrite speed state.
    let explicit_keep = value.get("value").and_then(Value::as_str) == Some("fast_keep_v1");
    if explicit_keep && matches!(engine, None | Some("codex" | "claude")) && fast.is_some_and(|fast| fast != "keep") {
        notices.push(apply_fast(state_dir, fast, notice_locale).await?);
    }
    if let Some(yolo) = picked("yolo") {
        notices.push(apply_yolo(state_dir, Some(yolo), notice_locale).await?);
    }
    if let Some(language) = picked("locale") {
        notices.push(apply_locale(state_dir, Some(language), notice_locale).await?);
    }
    if value.get("bridgeChatType").and_then(Value::as_str) == Some("group")
        && let Some(group) = picked("group").filter(|group| *group != "keep")
    {
        notices.push(apply_group(state_dir, value, Some(group), notice_locale).await?);
    }
    // There are at most five compact notices. Keep all of them, also when the
    // form submits every field at once.
    notices.retain(|notice| !notice.is_empty());
    let compact = notices.join(separator(notice_locale));
    Ok(if compact.is_empty() { host_t!(notice_locale, "已保存。") } else { host_t!(notice_locale, "已保存。{0}", compact) })
}

fn separator(locale: Locale) -> &'static str {
    match locale {
        Locale::En => "; ",
        Locale::Ja => "、",
        Locale::Zh => "；",
    }
}

async fn apply_engine(state_dir: &str, value: Option<&str>, locale: Locale) -> Res<String> {
    let Some(selected) = value.and_then(Engine::from_name).filter(|engine| ENGINES.iter().any(|(known, _)| known == engine)) else {
        return Ok(host_t!(locale, "无效的引擎选择。"));
    };
    let cfg = load_instance_config(state_dir).await;
    if cfg.is_dispatcher && matches!(selected, Engine::Pi | Engine::Omp) {
        return Ok(match (selected, is_chinese_locale(locale)) {
            (Engine::Omp, false) => "omp is available for ordinary Bots, not Superagent Bots.",
            (Engine::Omp, true) => "omp 仅用于普通 Bot，不支持幕僚长。",
            (_, false) => "Pi is available for ordinary Bots, not Superagent Bots.",
            (_, true) => "Pi 仅用于普通 Bot，不支持幕僚长。",
        }
        .to_owned());
    }
    let directory = state_dir.to_owned();
    let persist = move || async move { update_instance_config(&directory, move |config| apply_engine_selection(config, selected)).await };
    let (selection, reset) = if cfg.engine != selected {
        let cleared = SessionStore::new(&join(&[state_dir, "session.json"])).clear_all_then(persist).await?;
        (cleared.result, cleared.removed_count > 0)
    } else {
        (persist().await?, false)
    };
    let mut details = Vec::new();
    if selection.cleared_model {
        details.push(host_t!(locale, "已清除模型覆盖"));
    }
    if reset {
        details.push(host_t!(locale, "已重置会话绑定"));
    }
    let details = match (details.join(separator(locale)), locale) {
        (details, _) if details.is_empty() => details,
        (details, Locale::En) => format!(" ({details})"),
        (details, _) => format!("（{details}）"),
    };
    let restart = host_t!(locale, "请在「运行状态」安排此 Bot 空闲后重启以生效。");
    Ok(host_t!(locale, "引擎已设为 {0}{1}。{2}", selected.as_str(), details, restart))
}

async fn apply_fast(state_dir: &str, value: Option<&str>, locale: Locale) -> Res<String> {
    let engine = load_instance_config(state_dir).await.engine;
    if engine == Engine::Claude {
        return match value {
            // Never enable Claude's paid Fast mode from the unconfirmed /config card.
            // Check native eligibility and direct the user to the confirmed Speed mode flow.
            Some("on") => claude_fast_advice(state_dir, locale).await,
            Some("off") => {
                update_instance_config(state_dir, |config| {
                    config.insert("claudeFastMode".to_owned(), false.into());
                    Ok(())
                })
                .await?;
                Ok(host_t!(locale, "Claude Fast Mode 已关闭。"))
            }
            _ => Ok(host_t!(locale, "无效的 Fast Mode 选择。")),
        };
    }
    if engine != Engine::Codex {
        return Ok(host_t!(locale, "当前引擎（{0}）不支持原生 Fast Mode。", engine.as_str()));
    }
    let on = match value {
        Some("on") => true,
        Some("off") => false,
        _ => return Ok(host_t!(locale, "无效的 Fast Mode 选择。")),
    };
    let inherited = if on { None } else { normalized_tier(load_codex_user_defaults(&Env::current()).await.service_tier.as_deref()) };
    update_instance_config(state_dir, move |config| {
        if on {
            config.insert("codexServiceTier".to_owned(), "fast".into());
        } else if inherited.is_some_and(|tier| tier != SpeedTier::Default) {
            config.insert("codexServiceTier".to_owned(), "default".into());
        } else {
            config.shift_remove("codexServiceTier");
        }
        Ok(())
    })
    .await?;
    Ok(host_t!(locale, if on { "Codex Fast Mode 已开启。" } else { "Codex Fast Mode 已关闭。" }))
}

async fn claude_fast_advice(state_dir: &str, locale: Locale) -> Res<String> {
    let snapshot = speed_settings::speed_settings(state_dir, Engine::Claude).await?;
    let Some(settings) = snapshot.prop("settings").filter(|_| snapshot.bool_prop("ok") == Some(true)) else {
        return Ok(host_t!(locale, "当前引擎或 CLI 版本暂不支持开启 Claude Fast Mode。"));
    };
    let fast = settings.arr_prop("tiers").into_iter().flatten().find(|tier| tier.str_prop("id") == Some("fast"));
    if settings.bool_prop("supported") != Some(true) || fast.is_none_or(|tier| tier.bool_prop("eligible") != Some(true)) {
        let reason = fast.and_then(|tier| tier.str_prop("reason")).or_else(|| settings.str_prop("reason"));
        let reason = reason.map_or_else(|| host_t!(locale, "未通过原生能力检查"), str::to_owned);
        return Ok(host_t!(locale, "当前模型或账号暂不支持开启 Claude Fast Mode：{0}", reason));
    }
    Ok(host_t!(
        locale,
        "启用 Claude Fast Mode 会按更高单价消耗额度并使用独立 prompt cache（仅对支持的模型生效），本次尚未修改设置。请在聊天内打开「速度模式」确认，或发送 `/fast on confirm` 确认启用。"
    ))
}

async fn apply_yolo(state_dir: &str, value: Option<&str>, locale: Locale) -> Res<String> {
    let (mode, done) = match value {
        Some("on") => (ApprovalMode::FullAuto, "YOLO/full-auto 已开启。"),
        Some("off") => (ApprovalMode::Normal, "YOLO 已关闭，恢复普通审批。"),
        Some("unsafe") => (ApprovalMode::Bypass, "YOLO unsafe/bypass 已开启。"),
        _ => return Ok(host_t!(locale, "无效的 YOLO 选择。")),
    };
    if mode == ApprovalMode::FullAuto {
        let refusal = match load_instance_config(state_dir).await.engine {
            Engine::Pi => Some("Pi 不提供带沙箱的 full-auto，权限未更改；请选择普通审批或 unsafe bypass。"),
            Engine::Omp => Some("omp 不提供带沙箱的 full-auto，权限未更改；请选择普通审批或 unsafe bypass。"),
            Engine::CustomAcp => {
                Some("自定义 ACP Agent 不提供带沙箱的 full-auto，权限未更改。逐项确认请用 /yolo off；自动同意工具请求请用 /yolo unsafe，这不会提供 OS 沙箱。")
            }
            Engine::Opencode => Some("OpenCode 不提供带沙箱的 full-auto，权限未更改；请选择普通审批或 unsafe bypass。"),
            _ => None,
        };
        if let Some(refusal) = refusal {
            return Ok(host_t!(locale, refusal));
        }
    }
    update_instance_approval_mode(state_dir, mode).await?;
    Ok(host_t!(locale, done))
}

async fn apply_locale(state_dir: &str, value: Option<&str>, locale: Locale) -> Res<String> {
    let Some(language) = value.and_then(Locale::from_name) else { return Ok(host_t!(locale, "无效的语言选择。")) };
    update_instance_config(state_dir, move |config| {
        config.insert("locale".to_owned(), language.as_str().into());
        Ok(())
    })
    .await?;
    let done = match language {
        Locale::En => "语言已设为英文。",
        Locale::Ja => "语言已设为日语。",
        Locale::Zh => "语言已设为中文。",
    };
    Ok(host_t!(language, done))
}

async fn apply_group(state_dir: &str, value: &Map<String, Value>, action: Option<&str>, locale: Locale) -> Res<String> {
    let text = |key: &str| value.get(key).and_then(Value::as_str);
    apply_gateway_group_mode(GroupModeRequest {
        state_dir: state_dir.to_owned(),
        chat_id: text("larkChatId").map(str::to_owned),
        group: text("bridgeChatType") == Some("group"),
        action: action.unwrap_or("status").to_owned(),
        locale,
        default_mention: None,
    })
    .await
}

fn config_form(context: &ConfigCardContext, cfg: &InstanceConfig, approval_mode: ApprovalMode) -> Value {
    let locale = context.locale;
    let text = |key: &str| host_t!(locale, key);
    let yolo = match approval_mode {
        ApprovalMode::Bypass => "unsafe",
        ApprovalMode::FullAuto => "on",
        ApprovalMode::Normal => "off",
    };
    let mut yolos = vec![("off", text("YOLO 关")), ("unsafe", "Unsafe bypass".to_owned())];
    if has_full_auto(cfg.engine) {
        yolos.insert(0, ("on", text("YOLO 开")));
    }
    let engines = offered_engines(cfg.is_dispatcher).map(|(engine, label)| (engine.as_str(), label.to_owned()));
    let mut elements = vec![
        markdown(text("**引导式设置**\n可以一次调整多项配置后提交。下面的快捷按钮仍然可以单点修改。")),
        select_static("engine", cfg.engine.as_str(), engines),
        select_static("fast", "keep", [("keep", text("保持当前速度设置")), ("on", text("Fast 开")), ("off", text("Fast 关"))]),
        select_static("yolo", yolo, yolos),
        select_static("locale", locale.as_str(), LOCALES.map(|(code, label)| (code.as_str(), label.to_owned()))),
    ];
    if context.bridge_chat_type == BridgeChatType::Group {
        elements.push(select_static("group", "keep", [("keep", text("保持当前群聊设置")), ("all", text("监听普通消息")), ("at", text("仅 @bot"))]));
    }
    elements.push(node! {
        "tag": "button",
        "text": plain_text(text("保存设置")),
        "type": "primary",
        "width": "fill",
        "form_action_type": "submit",
        "behaviors": action("submit", "fast_keep_v1", context),
    });
    node! { "tag": "form", "name": "lark_config_form", "elements": elements }
}

fn select_static<'a>(name: &str, initial: &str, options: impl IntoIterator<Item = (&'a str, String)>) -> Value {
    let options: Vec<Value> = options.into_iter().map(|(value, label)| node! { "text": plain_text(label), "value": value }).collect();
    node! { "tag": "select_static", "name": name, "initial_option": initial, "options": options }
}

fn section(title: String, buttons: Vec<Value>) -> Value {
    let mut elements = vec![markdown(format!("**{title}**"))];
    elements.extend(buttons);
    node! {
        "tag": "column_set",
        "flex_mode": "none",
        "background_style": "default",
        "columns": vec![node! { "tag": "column", "width": "weighted", "weight": 1, "elements": elements }],
    }
}

fn button(label: String, kind: &str, name: &str, value: &str, context: &ConfigCardContext) -> Value {
    node! { "tag": "button", "text": plain_text(label), "width": "fill", "type": kind, "behaviors": action(name, value, context) }
}

fn action(name: &str, value: &str, context: &ConfigCardContext) -> Value {
    callback(node! {
        "cctb_lark": "config",
        "action": name,
        "value": value,
        "conversationKey": context.conversation_key.as_str(),
        "bridgeChatType": context.bridge_chat_type.as_str(),
        "replyInThread" ?: context.reply_in_thread.then_some(true),
        "larkChatId": context.lark_chat_id.as_str(),
        "bridgeChatId": context.bridge_chat_id,
    })
}
