//! `src/core/slash-command-registry.ts`
use serde::{Serialize, Serializer};
use tb_js::string::trim;
use tb_js::{json, re};

pub struct CoreSlashCommand {
    pub command: &'static str,
    /// Also the default for every other language.
    pub en: &'static str,
    pub zh: &'static str,
    pub ja: &'static str,
}

/// `{ command, description: { defaultValue, i18n } }`, as clients receive it.
impl Serialize for CoreSlashCommand {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let i18n = json!({ "en_us": self.en, "zh_cn": self.zh, "ja_jp": self.ja });
        json!({ "command": self.command, "description": { "defaultValue": self.en, "i18n": i18n } }).serialize(serializer)
    }
}

const fn define(command: &'static str, en: &'static str, zh: &'static str, ja: &'static str) -> CoreSlashCommand {
    CoreSlashCommand { command, en, zh, ja }
}

pub static CORE_SLASH_COMMANDS: &[CoreSlashCommand] = &[
    define("help", "Show TaroBird help and command groups", "查看 TaroBird 帮助与命令分类", "TaroBird のヘルプとコマンド一覧を表示"),
    define("status", "Show engine, session, and runtime status", "查看引擎、会话与运行状态", "エンジン、セッション、実行状態を表示"),
    define("usage", "Show token usage and cost for this bot", "查看当前 Bot 的用量与成本", "この Bot のトークン使用量とコストを表示"),
    define("btw", "Ask a side question without changing the session", "旁问一个不影响当前会话的问题", "セッションを変更せずに補足質問をする"),
    define("ask", "Delegate a prompt to another configured bot", "把任务委托给另一个已配置 Bot", "別の設定済み Bot にタスクを委任する"),
    define("engine", "Inspect or switch the agent engine", "查看或切换 Agent 引擎", "Agent エンジンを確認または切り替える"),
    define("model", "Inspect or change the current model", "查看或切换当前模型", "現在のモデルを確認または変更する"),
    define("effort", "Inspect or change reasoning effort", "查看或调整推理强度", "推論レベルを確認または変更する"),
    define("fast", "Inspect or toggle native speed mode", "查看或切换原生速度模式", "ネイティブ速度モードを確認または切り替える"),
    define("yolo", "Inspect or change tool approval mode", "查看或调整工具审批模式", "ツール承認モードを確認または変更する"),
    define("config", "Open the interactive settings panel", "打开交互式设置面板", "対話型の設定パネルを開く"),
    define("stream", "Inspect or toggle typewriter streaming", "查看或切换打字机流式输出", "タイプライターストリーミングを確認または切り替える"),
    define("timeout", "Inspect or change runtime safeguards", "查看或调整任务超时保护", "実行タイムアウト保護を確認または変更する"),
    define("steer", "Inspect or change the mid-turn steering window", "查看或调整任务中途引导窗口", "実行中の指示追加ウィンドウを確認または変更する"),
    define("account", "Show the bound Feishu or Lark app", "查看当前绑定的飞书或 Lark 应用", "連携中の Feishu / Lark アプリを表示"),
    define(
        "goal",
        "Manage the native goal; Codex also supports pause, resume and edit",
        "管理原生目标；Codex 支持暂停、恢复和编辑",
        "ネイティブ目標を管理（Codex は一時停止・再開・編集にも対応）",
    ),
    define("resume", "Find or bind an existing native agent session", "查找或绑定已有原生 Agent 会话", "既存のネイティブ Agent セッションを検索・紐付け"),
    define("detach", "Detach the current native agent session", "解绑当前原生 Agent 会话", "現在のネイティブ Agent セッションの紐付けを解除"),
    define("reset", "Reset the current chat session binding", "重置当前聊天的会话绑定", "現在のチャットのセッション紐付けをリセット"),
    define(
        "restart",
        "Close this chat's engine process and reopen the session on the next message",
        "结束当前对话的引擎进程，保留会话，下次发消息时启动",
        "このチャットのエンジンプロセスを終了し、セッションを保持したまま次のメッセージで起動",
    ),
    define("stop", "Stop the current running task", "停止当前正在运行的任务", "現在実行中のタスクを停止"),
    define("q", "Force a message into the task queue", "强制把消息作为新任务排队", "メッセージを新しいタスクとして強制キューイング"),
    define("bg", "Inspect or stop engine background processes", "查看或停止引擎后台进程", "エンジンのバックグラウンドプロセスを確認または停止"),
    define("continue", "Continue the latest waiting archive analysis", "继续最近一个等待中的压缩包分析", "待機中の最新アーカイブ解析を続行"),
    define("context", "Show engine context usage where supported", "查看支持引擎的上下文用量", "対応エンジンのコンテキスト使用量を表示"),
    define("compact", "Compact the current native agent session", "压缩当前原生 Agent 会话", "現在のネイティブ Agent セッションを圧縮"),
    define("ultrareview", "Run the Claude deep-review workflow", "运行 Claude 深度审查流程", "Claude の詳細レビューワークフローを実行"),
    define("cron", "Manage reminders and scheduled agent tasks", "管理提醒与定时 Agent 任务", "リマインダーと定期 Agent タスクを管理"),
    define("board", "Manage durable Kanban tasks", "管理持久化看板任务", "永続カンバンタスクを管理"),
    define("mini", "Manage lightweight peer agents in threads", "管理话题中的轻量 Peer Agent", "スレッド内の軽量 Peer Agent を管理"),
    define("fan", "Run a prompt across configured peers in parallel", "让已配置 Peer 并行执行同一任务", "設定済みの Peer 全体でプロンプトを並列実行"),
    define("chain", "Run a prompt through configured peers in sequence", "让已配置 Peer 串行执行任务", "設定済みの Peer でプロンプトを順次実行"),
    define("verify", "Execute locally, then ask a peer to verify", "本地执行后再交给 Peer 复核", "ローカルで実行し、別の Peer に検証を依頼"),
    define("group", "Manage group access and mention mode", "管理群授权与 @ 提及模式", "グループ権限とメンションモードを管理"),
    define("invite", "Grant group or user access by mention", "通过 @ 提及授予群或用户访问权", "@ メンションでグループまたはユーザーにアクセス権を付与"),
    define("remove", "Revoke group or user access by mention", "通过 @ 提及撤销群或用户访问权", "@ メンションでグループまたはユーザーのアクセス権を剥奪"),
    define("newgroup", "Create and authorize a new project group", "创建并授权新的项目群", "新しいプロジェクトグループを作成して承認"),
    define("newtopic", "Create and authorize a new topic group", "创建并授权新的话题群", "新しいトピックグループを作成して承認"),
    define("approve", "Approve a pending tool request", "批准待处理的工具请求", "保留中のツールリクエストを承認"),
    define("approve-session", "Approve using the request's extended scope", "按请求显示的持续授权范围批准", "リクエストの拡張スコープで承認"),
    define("deny", "Deny a pending tool request", "拒绝待处理的工具请求", "保留中のツールリクエストを拒否"),
    define("meeting", "Join, inspect, invite to, or end a meeting", "加入、查看、邀请成员或结束会议", "会議への参加・確認・招待・終了"),
];

/// These are implemented but intentionally omitted from the native picker:
/// aliases would add noise, while /approval is an internal text fallback.
/// "kanban" is the documented alias of /board (docs/slash-commands.md); dropping
/// it from this set silently ate /kanban in mention-only groups.
const LARK_HIDDEN_OR_ALIAS_COMMANDS: [&str; 4] = ["start", "queue", "approval", "kanban"];

/// Return true only for a command TaroCub actually implements, not an absolute path.
pub fn is_taro_cub_core_slash_command(content: Option<&str>) -> bool {
    let command =
        re!(r"^\/([a-z][a-z0-9_-]*)(?:@[a-z0-9_][a-z0-9_.-]*)?(?=\s|$)", "i").exec(trim(content.unwrap_or(""))).map(|found| found.at(1).to_lowercase());
    command.is_some_and(|command| CORE_SLASH_COMMANDS.iter().any(|known| known.command == command) || LARK_HIDDEN_OR_ALIAS_COMMANDS.contains(&command.as_str()))
}
