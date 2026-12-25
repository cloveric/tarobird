//! `src/gateway/commands.ts`
use std::borrow::Cow;

use serde::{Serialize, Serializer};
use tb_js::string::trim;
use tb_js::{Res, json, obj};
use tb_locale::{Locale, host_t};
use tb_protocol::slash_command_registry::CORE_SLASH_COMMANDS;

use crate::antigravity_commands::{ANTIGRAVITY_APP_COMMANDS, ANTIGRAVITY_EXCLUDED_COMMANDS};
use crate::group_mode::{GatewayGroupModeStore, GroupReplyMode, gateway_requires_mention};
use crate::pi_commands::PI_APP_COMMANDS;

/// Who handles a command of the core list in the App.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandPolicy {
    /// The message core, as in every channel.
    Shared,
    /// The App has its own way; the command only explains it.
    Native,
    /// Needs the Feishu channel.
    Feishu,
}

/// Every core command has an explicit place in the App; a test rejects new
/// entries until someone has decided about them.
pub fn gateway_command_policy(command: &str) -> Option<CommandPolicy> {
    match command {
        "help" | "status" | "usage" | "btw" | "ask" | "engine" | "model" | "effort" | "fast" | "yolo" | "config" | "stream" | "timeout" | "goal" | "resume"
        | "detach" | "reset" | "restart" | "stop" | "q" | "bg" | "continue" | "context" | "compact" | "ultrareview" | "cron" | "board" | "mini" | "fan"
        | "chain" | "verify" | "approve" | "approve-session" | "deny" => Some(CommandPolicy::Shared),
        "steer" | "account" | "group" | "invite" | "remove" | "newgroup" | "newtopic" => Some(CommandPolicy::Native),
        "meeting" => Some(CommandPolicy::Feishu),
        _ => None,
    }
}

/// One entry of the command list of the App:
/// `{ command, description: { defaultValue, i18n } }`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppCommand {
    pub command: Cow<'static, str>,
    /// Also the default for every other language.
    pub en: Cow<'static, str>,
    pub zh: Cow<'static, str>,
    pub ja: Option<Cow<'static, str>>,
}

pub(crate) const fn app_command(command: &'static str, en: &'static str, zh: &'static str, ja: &'static str) -> AppCommand {
    AppCommand { command: Cow::Borrowed(command), en: Cow::Borrowed(en), zh: Cow::Borrowed(zh), ja: Some(Cow::Borrowed(ja)) }
}

pub(crate) const fn bilingual_command(command: &'static str, en: &'static str, zh: &'static str) -> AppCommand {
    AppCommand { command: Cow::Borrowed(command), en: Cow::Borrowed(en), zh: Cow::Borrowed(zh), ja: None }
}

impl AppCommand {
    fn description(&self, locale: Locale) -> &str {
        match (locale, &self.ja) {
            (Locale::Zh, _) if !self.zh.is_empty() => &self.zh,
            (Locale::Ja, Some(ja)) if !ja.is_empty() => ja,
            _ => &self.en,
        }
    }
}

impl Serialize for AppCommand {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let i18n = obj! { "en_us": &*self.en, "zh_cn": &*self.zh, "ja_jp" ?: self.ja.as_deref() };
        json!({ "command": self.command, "description": { "defaultValue": self.en, "i18n": i18n } }).serialize(serializer)
    }
}

static OPENCODE_APP_COMMANDS: [AppCommand; 4] = [
    app_command(
        "plan",
        "Switch to read-only Plan mode (or run a task in Plan mode)",
        "切换到 Plan（只读规划）模式，或以规划模式执行任务",
        "読み取り専用の Plan モードに切り替え（または Plan モードで実行）",
    ),
    app_command("build", "Switch back to Build mode (default agent)", "切换回 Build（默认执行）模式", "Build（既定エージェント）モードに戻す"),
    app_command("init", "Guided AGENTS.md setup", "引导生成或更新工作区 AGENTS.md", "AGENTS.md のガイド付きセットアップ"),
    app_command("review", "Review changes [commit|branch|pr]", "审查代码改动 [commit|branch|pr]", "変更をレビュー [commit|branch|pr]"),
];

static GROUP_COMMAND: AppCommand = app_command(
    "group",
    "Set this Bot's group or topic reply mode (status/all/at)",
    "设置此 Bot 在当前群组或话题的回复模式（status/all/at）",
    "このグループまたはトピックでの Bot の返信モードを設定（status/all/at）",
);

fn is_core(command: &str) -> bool {
    CORE_SLASH_COMMANDS.iter().any(|core| core.command == command)
}

/// What the App offers after a `/`. `engine_commands` are the live engine's
/// own `(name, description)`; a Host command of the same name wins, since the
/// Host handles it first. `supports_restart` defaults to what the engine is
/// known to do.
pub fn gateway_commands(engine: &str, query: &str, engine_commands: &[(String, String)], supports_restart: Option<bool>) -> Vec<AppCommand> {
    let prefix = query.strip_prefix('/').unwrap_or(query).to_lowercase();
    let supports_restart = supports_restart.unwrap_or(matches!(engine, "claude" | "pi" | "kimi" | "opencode"));
    let offered = |command: &str| {
        (gateway_command_policy(command) == Some(CommandPolicy::Shared) || command == "group")
            && match command {
                "fast" => matches!(engine, "codex" | "claude"),
                "ultrareview" => engine == "claude",
                "restart" => supports_restart,
                _ => true,
            }
            && command.starts_with(&prefix)
    };
    let mut commands: Vec<AppCommand> = CORE_SLASH_COMMANDS
        .iter()
        .filter(|core| offered(core.command))
        .map(|core| if core.command == "group" { GROUP_COMMAND.clone() } else { app_command(core.command, core.en, core.zh, core.ja) })
        .collect();
    if engine == "pi" {
        // Pi's own description of a command that the core also has.
        for command in &mut commands {
            if let Some(own) = PI_APP_COMMANDS.iter().find(|own| own.command == command.command) {
                *command = own.clone();
            }
        }
        let shared: Vec<_> = commands.iter().map(|command| command.command.clone()).collect();
        commands.extend(PI_APP_COMMANDS.iter().filter(|own| !shared.contains(&own.command) && own.command.starts_with(&prefix)).cloned());
        return commands;
    }
    let (curated, excluded): (&[AppCommand], &[&str]) = match engine {
        "opencode" => (&OPENCODE_APP_COMMANDS, &[]),
        "antigravity" => (&ANTIGRAVITY_APP_COMMANDS, &ANTIGRAVITY_EXCLUDED_COMMANDS),
        "omp" => (&[], &[]),
        _ => return commands,
    };
    let mut seen: Vec<String> = Vec::new();
    for own in curated {
        let name = own.command.to_lowercase();
        if is_core(&name) || seen.contains(&name) {
            continue;
        }
        if name.starts_with(&prefix) {
            commands.push(own.clone());
        }
        seen.push(name);
    }
    for (name, description) in engine_commands {
        let command = name.to_lowercase();
        // omp has its own `/fast`; the core one is not offered for it.
        let taken = is_core(&command) && !(engine == "omp" && command == "fast");
        if taken || seen.contains(&command) || excluded.contains(&command.as_str()) || !command.starts_with(&prefix) {
            continue;
        }
        let text: Cow<'static, str> = Some(trim(description)).filter(|text| !text.is_empty()).unwrap_or(name).to_owned().into();
        let ja = (engine != "antigravity").then(|| text.clone());
        commands.push(AppCommand { command: name.clone().into(), en: text.clone(), zh: text, ja });
        seen.push(command);
    }
    commands
}

fn pick(locale: Locale, en: &str, zh: &str, ja: &str) -> String {
    let text = match locale {
        Locale::Ja => ja,
        Locale::Zh => zh,
        Locale::En => en,
    };
    text.to_owned()
}

/// Hub membership owns access; only this Bot's reply policy in this
/// conversation changes. Never touches the Feishu allowlist.
pub async fn apply_gateway_group_mode(
    state_dir: &str,
    chat_id: Option<&str>,
    is_group: bool,
    action: &str,
    locale: Locale,
    default_requires_mention: bool,
) -> Res<String> {
    let Some(chat_id) = chat_id.filter(|id| is_group && id.starts_with("gw_")) else {
        return Ok(pick(
            locale,
            "Use /group status|all|at inside a group or topic. Access is managed by Hub device pairing and conversation membership.",
            "请在群组或话题中使用 /group status|all|at。访问权限由 Hub 设备配对和会话成员管理。",
            "グループまたはトピック内で /group status|all|at を使用してください。アクセス権は Hub のデバイス連携と会話メンバーで管理されます。",
        ));
    };
    match action {
        "all" => GatewayGroupModeStore::new(state_dir).set(chat_id, GroupReplyMode::All).await?,
        "at" => GatewayGroupModeStore::new(state_dir).set(chat_id, GroupReplyMode::At).await?,
        "" | "status" => {}
        _ => {
            return Ok(pick(
                locale,
                "Use /group status|all|at to manage this Bot's reply mode here. Manage devices in Settings → Device management; create or archive groups in the conversation list.",
                "使用 /group status|all|at 管理此 Bot 在当前群的回复模式。设备授权请到「设置 → 设备管理」；群组创建和归档请在会话列表操作。",
                "ここでの Bot の返信モードを管理するには /group status|all|at を使用してください。デバイスの承認は「設定 → デバイス管理」、グループの作成やアーカイブは会話一覧から行えます。",
            ));
        }
    }
    let mode = if gateway_requires_mention(state_dir, chat_id, default_requires_mention).await? { "at" } else { "all" };
    // The Host group policy owns delivery; this compatibility override cannot
    // expand or suppress the recipients selected by the Host.
    Ok(pick(
        locale,
        &format!(
            "In App groups and topics, group settings choose who receives a message: ordinary chat requires @mentions; parallel replies address everyone unless specific Bots are mentioned. This Bot's saved reply mode here is \"{mode}\" (kept for compatibility; it does not change delivery). Choose parallel replies, sequential or independent discussion in the group settings."
        ),
        &format!(
            "App 群组／话题由群设置决定投递：普通群聊只响应 @；并行回复在未 @ 时发给全员，@ 时只发给被点名的 Bot。此 Bot 在当前群保存的回复模式为「{mode}」（仅为兼容保留，不改变投递）。并行回复、轮流讨论或独立评议请在群设置中选择。"
        ),
        &format!(
            "App のグループ／トピックでは、グループ設定によって配信先が決まります。通常チャットでは @メンションにのみ応答し、並列返信では @ がなければ全員、@ があれば指定された Bot のみに届きます。このグループに保存されているこの Bot の返信モードは「{mode}」です（互換性維持のため保持されており、配信動作は変更されません）。並列返信・順番に議論・独立コメントはグループ設定から選択してください。"
        ),
    ))
}

/// Why a core command is not carried out in the App and what to do instead.
pub fn gateway_native_command_help(command: &str, locale: Locale) -> Option<String> {
    if !matches!(gateway_command_policy(command), Some(CommandPolicy::Native | CommandPolicy::Feishu)) {
        return None;
    }
    Some(match command {
        "steer" => pick(
            locale,
            "In the App, Send queues a new turn and the Steer button adds text to the current task. Unsupported engines report their limit. /steer automatic-window settings belong to the Feishu surface; this command does not change them here.",
            "App 中，普通发送会排队另起一轮；输入补充文字后点击「引导」，即可补充当前任务。不支持的引擎会明确说明。/steer 自动窗口设置属于飞书端，此处不会修改。",
            "App では、通常の送信は新しいターンとしてキューに入り、追加テキストを入力して「誘導」を押すと現在のタスクに指示を追加できます。非対応のエンジンはその旨を通知します。/steer の自動ウィンドウ設定は Feishu 向けのため、ここでは変更されません。",
        ),
        "meeting" => pick(
            locale,
            "Feishu meeting commands require the Feishu channel. You can send recordings or video files here for the Bot to process.",
            "飞书会议操作需要在飞书端使用。你可以在这里发送录音或视频文件，让 Bot 处理。",
            "Feishu 会議コマンドは Feishu チャネルでのみ利用できます。ここには録音や動画ファイルを送信して Bot に処理させることができます。",
        ),
        "newgroup" => pick(
            locale,
            "Choose New group in the conversation list, then select existing Bots. This reuses their settings and starts separate sessions.",
            "在会话列表选择「新建群组」，再选择已有 Bot。沿用 Bot 的配置，群组使用独立会话。",
            "会話一覧で「新規グループ」を選び、既存の Bot を選択してください。Bot の設定を引き継ぎつつ独立したセッションが開始されます。",
        ),
        "newtopic" => pick(
            locale,
            "Open a group and choose New topic. Topics inherit its Bots and keep their own history and sessions.",
            "进入群组后选择「新建话题」。话题继承群里的 Bot，拥有独立的消息记录和会话。",
            "グループを開いて「新規トピック」を選択してください。トピックはグループの Bot を引き継ぎ、独自の履歴とセッションを保持します。",
        ),
        "group" => pick(
            locale,
            "Create groups and topics in the conversation list. Mention a Bot to select who responds. Device access is managed in Settings → Device management.",
            "在会话列表创建群组和话题；在消息中 @ Bot 选择由谁回应。设备访问权限在「设置 → 设备管理」中管理。",
            "会話一覧からグループやトピックを作成し、メッセージ内で @ Bot と指定して応答する Bot を選びます。デバイスのアクセス権は「設定 → デバイス管理」で管理できます。",
        ),
        _ => pick(
            locale,
            "This App connects through your Hub. Pair or revoke your own devices in Settings → Device management. Pairing grants your account access; it is not a restricted guest invitation.",
            "App 通过你的 Hub 连接。在「设置 → 设备管理」中配对或吊销自己的设备。配对会授予你的账号权限，不能当作受限访客邀请。",
            "この App はあなたの Hub 経由で接続します。「設定 → デバイス管理」で自分のデバイスをペアリングまたは取り消しできます。ペアリングはアカウントへのアクセス権を付与するものであり、制限付きゲスト招待ではありません。",
        ),
    })
}

pub fn render_gateway_help(engine: &str, locale: Locale, supports_restart: Option<bool>) -> String {
    let mut parts = vec![
        pick(locale, "**TaroBird App help**", "**TaroBird App 使用帮助**", "**TaroBird App ヘルプ**"),
        pick(
            locale,
            "Create a Bot once with its engine, model and effort. New chats reuse that Bot's settings and start separate sessions. Create groups from the conversation list, and topics inside a group. Mention a Bot to choose who responds.",
            "Bot 创建时设置引擎、模型和 effort；「新对话」沿用 Bot 配置并开启独立会话。会话列表可新建群组，群里可新建话题，用 @ 选择回应的 Bot。",
            "Bot を作成する際にエンジン、モデル、effort を設定します。「新しいチャット」では Bot の設定を引き継ぎつつ別のセッションを開始します。会話一覧からグループを、グループ内からトピックを作成でき、@ メンションで応答する Bot を選べます。",
        ),
        pick(
            locale,
            "Messages, files, replies and card actions sync across paired devices. Add text to pictures, files or voice recordings before sending. Quote and forward from the message menu.",
            "消息、文件、回复和卡片操作会同步到已配对设备。图片、文件和录音都可附文字一起发送；消息菜单支持引用和转发。",
            "メッセージ、ファイル、返信、カード操作はペアリング済みデバイス間で同期されます。画像・ファイル・音声録音にテキストを添えて送信でき、メッセージメニューから引用や転送も行えます。",
        ),
    ];
    let commands = gateway_commands(engine, "", &[], supports_restart);
    parts.extend(commands.iter().map(|command| format!("- `/{}` — {}", command.command, command.description(locale))));
    parts.push(match engine {
        "pi" => pick(
            locale,
            "Pi model and thinking commands apply to the current conversation; Bot defaults remain separate. While Pi is replying, plain-text Send supplements that task; choose Next turn to use the Host queue. If the task can no longer receive input and delivery is definitely rejected, the unchanged message goes to the next turn; uncertain delivery is never resent automatically. Extension commands wait for their own turn; templates and skills can supplement the current task. Use Pi conversation settings to adjust the live model. Login, logout and terminal-only actions explain their native terminal route.",
            "Pi 的模型和思考强度命令只调整当前对话，Bot 默认设置另行管理。回复中发送纯文字会补充当前任务；选择「下一轮」进入主机队列。任务已不能接收补充且确认未送达时，未改动的消息会转到下一轮；结果待确认时不会自动重发。扩展命令会单独排队执行；模板和技能可补充当前任务。「Pi 对话设置」可调整运行中的模型。登录、退出登录和终端专属操作会说明原生终端入口。",
            "Pi のモデルおよび思考レベルコマンドはこの会話にのみ適用され、Bot の既定設定とは別に管理されます。Pi の返信中に通常のテキストを送信すると実行中タスクへの補足となり、「次のターン」を選ぶと Host キューに入ります。タスクが補足を受け付けられず未送信が確定した場合、元のメッセージはそのまま次のターンに回ります（送信成否が不明なものは自動再送しません）。拡張機能コマンドは順番待ちで実行され、テンプレートやスキルは現在のタスクを補足できます。「Pi 会話設定」から稼働中のモデルを調整でき、ログイン・ログアウトや端末専用操作についてはネイティブ端末での手順が案内されます。",
        ),
        "antigravity" => host_t!(
            locale,
            "Antigravity Bot 支持在对话中直接使用原生工作流命令（`/swarm`、`/swarm board`、`/grill-me`、`/plan`、`/teamwork`、`/run-workflow`、`/browser`、`/goal`、`/learn`、`/schedule`、`/boost`）以及 Antigravity ACP 动态广播的工作区 Skill。`/btw` 使用独立会话。桌面端专属命令 `/automation` 会指引使用 TaroBird `/cron` 或 `/schedule`。"
        ),
        "opencode" => pick(
            locale,
            "OpenCode supports dynamic provider/model selection, per-model effort levels, /plan and /build mode switching, native /goal, /compact, /context, /resume, /btw side sessions, /restart, and native mid-turn steering via Steer.",
            "OpenCode 支持动态 provider/model 模型选择、各模型思考强度、/plan 与 /build 模式切换、原生 /goal、/compact、/context、/resume、/btw 旁白会话、/restart，以及通过「引导」在任务执行中原生补充。",
            "OpenCode は動的な provider/model 選択、モデルごとの思考強度、/plan と /build のモード切替、ネイティブ /goal、/compact、/context、/resume、/btw サイドセッション、/restart、および「誘導」によるターン途中からのネイティブ補足に対応しています。",
        ),
        _ => pick(
            locale,
            "Send queues a separate turn while a task is running. Use Steer for a plain-text instruction to the current task; Codex app-server and DeepSeek Harness integrations support this. The App does not apply the automatic /steer window. Engine-specific unsupported operations explain their limits. Engine changes require an idle restart from Operations.",
            "任务执行中，普通发送会排队另起一轮。点击「引导」将纯文字补充给当前任务；Codex app-server／DeepSeek Harness 接入支持此操作。App 不使用 /steer 自动引导窗口。不支持的引擎能力会明确说明。切换引擎后，在「运行状态」安排空闲后重启。",
            "タスクの実行中に通常の送信を行うと、別のターンとしてキューに入ります。「誘導」を使うと現在のタスクにテキストで指示を追加できます（Codex app-server／DeepSeek Harness 連携で対応）。App では /steer の自動ウィンドウは使用しません。エンジン固有の非対応機能はその制限が説明されます。エンジンを切り替えた後は「稼働状況」からアイドル時再起動を行ってください。",
        ),
    });
    parts.push(pick(
        locale,
        "Aliases: /start → /help, /queue → /q, /kanban → /board. Use /config for settings and each command without arguments for its usage. Pair and revoke your own devices in Settings → Device management.",
        "别名：/start 对应 /help，/queue 对应 /q，/kanban 对应 /board。常用设置见 /config；单独发送命令可查看用法。「设置 → 设备管理」可配对或吊销自己的设备。",
        "エイリアス：/start → /help、/queue → /q、/kanban → /board。各種設定には /config を、各コマンドの使い方は引数なしで送信して確認できます。自分のデバイスのペアリングや取り消しは「設定 → デバイス管理」で行えます。",
    ));
    parts.join("\n\n")
}
