//! `src/core/shared/board-commands.ts`: `/board`.
use tb_board::board_service::BoardService;
use tb_board::board_store::{
    BoardChecklistItem, BoardMutationOptions, BoardPlanInput, BoardReviewInput, BoardTaskActor, BoardTaskCardUpdate, BoardTaskInput, BoardTaskPriority,
    BoardTaskRecord, BoardTaskStatus, BoardTaskWorkspace, BoardTaskWorkspaceMode, BoardWipLimits, BoardWipLimitsPatch, RecoverStaleRunsInput,
    normalize_board_task_id,
};
use tb_board::mini_bus_store::{MiniBusPeerRecord, MiniBusStore};
use tb_engine_api::{AdapterUsage, Locale};
use tb_js::json::number_text;
use tb_js::string::{head16, len16, trim};
use tb_js::{Res, Value, bail, obj, re, z};
use tb_locale::host_t;

use crate::board_plan::{parse_board_plan_output, render_board_plan_prompt};
use crate::bus_config::{is_peer_allowed, load_bus_config};
use crate::turn_bookkeeping::{
    CommandContext, Handled, append_update_handle_audit_event_best_effort, maybe_reply_with_budget_exhausted, record_turn_usage_and_budget_audit,
};

#[derive(Clone, Debug, PartialEq)]
enum BoardAction {
    List { status: Option<BoardTaskStatus> },
    Show { id: String },
    Add { title: String },
    Desc { id: String, description: String },
    Accept { id: String, criterion: String },
    Priority { id: String, priority: BoardTaskPriority },
    Labels { id: String, labels: Vec<String> },
    CheckAdd { id: String, text: String },
    CheckDone { id: String, checklist_item_id: String, done: bool },
    Plan { goal: String },
    Assign { id: String, assignee: String },
    Dep { id: String, dependency_id: String },
    Limits { change: Option<(&'static str, f64)> },
    Workspace { id: String, workspace: BoardTaskWorkspace },
    Heartbeat { id: String, note: Option<String> },
    Recover { older_than_minutes: Option<f64> },
    Ready { id: String },
    Start { id: String },
    Run { id: String },
    Fail { id: String, reason: String },
    Runs { id: String },
    Block { id: String, reason: String },
    Unblock { id: String },
    Done { id: String, summary: Option<String> },
    Review { id: String, required: bool, reviewer: Option<String> },
    Approve { id: String },
    Reject { id: String, reason: String },
    Usage,
}

impl BoardAction {
    /// `action.kind`
    fn kind(&self) -> &'static str {
        match self {
            Self::List { .. } => "list",
            Self::Show { .. } => "show",
            Self::Add { .. } => "add",
            Self::Desc { .. } => "desc",
            Self::Accept { .. } => "accept",
            Self::Priority { .. } => "priority",
            Self::Labels { .. } => "labels",
            Self::CheckAdd { .. } => "checkAdd",
            Self::CheckDone { .. } => "checkDone",
            Self::Plan { .. } => "plan",
            Self::Assign { .. } => "assign",
            Self::Dep { .. } => "dep",
            Self::Limits { .. } => "limits",
            Self::Workspace { .. } => "workspace",
            Self::Heartbeat { .. } => "heartbeat",
            Self::Recover { .. } => "recover",
            Self::Ready { .. } => "ready",
            Self::Start { .. } => "start",
            Self::Run { .. } => "run",
            Self::Fail { .. } => "fail",
            Self::Runs { .. } => "runs",
            Self::Block { .. } => "block",
            Self::Unblock { .. } => "unblock",
            Self::Done { .. } => "done",
            Self::Review { .. } => "review",
            Self::Approve { .. } => "approve",
            Self::Reject { .. } => "reject",
            Self::Usage => "usage",
        }
    }
}

/// `None`: no `/board` command.
fn parse_board_command(text: &str) -> Option<BoardAction> {
    let found = re!(r"^\/(?:board|kanban)(?:@\w+)?(?:\s+([\s\S]+))?$", "i").exec(trim(text))?;
    let body = trim(found.get(1).unwrap_or(""));
    if matches!(&*body.to_lowercase(), "" | "list" | "status") {
        return Some(BoardAction::List { status: None });
    }
    let mut words = re!(r"\s+").split(body).into_iter();
    let action = words.next().unwrap_or("").to_lowercase();
    Some(parse_board_action(&action, &words.collect::<Vec<_>>()).unwrap_or(BoardAction::Usage))
}

/// The original joins the words behind the action with single spaces, so its
/// patterns only ever see that form. `None` is a wrong use.
fn parse_board_action(action: &str, words: &[&str]) -> Option<BoardAction> {
    use BoardAction as Action;
    let rest = || Some(words.join(" ")).filter(|rest| !rest.is_empty());
    let id = || words.first().map(|id| (*id).to_owned());
    // `^(\S+)\s+([\s\S]+)$`
    let id_and_text = || Some((id()?, Some(words.get(1..)?.join(" ")).filter(|text| !text.is_empty())?));
    // `^(\S+)(?:\s+([\s\S]+))?$`
    let id_and_note = || Some((id()?, words.get(1..).filter(|words| !words.is_empty()).map(|words| words.join(" "))));

    Some(match action {
        "add" | "create" | "new" => Action::Add { title: rest()? },
        "plan" | "decompose" => Action::Plan { goal: rest()? },
        "desc" | "describe" | "description" => id_and_text().map(|(id, description)| Action::Desc { id, description })?,
        "accept" | "criteria" => id_and_text().map(|(id, criterion)| Action::Accept { id, criterion })?,
        "priority" => match words {
            [id, priority] => Action::Priority { id: (*id).to_owned(), priority: BoardTaskPriority::from_name(priority)? },
            _ => return None,
        },
        "labels" | "label" => {
            id_and_text()?;
            Action::Labels { id: id()?, labels: words[1..].iter().map(|label| (*label).to_owned()).collect() }
        }
        "check" | "checklist" => {
            let [id, verb, text @ ..] = words else { return None };
            let (id, text) = ((*id).to_owned(), text.join(" "));
            match &*verb.to_ascii_lowercase() {
                _ if text.is_empty() => return None,
                "add" => Action::CheckAdd { id, text },
                verb @ ("done" | "todo") => Action::CheckDone { id, checklist_item_id: text, done: verb == "done" },
                _ => return None,
            }
        }
        "list" => Action::List { status: Some(BoardTaskStatus::from_name(&rest()?).filter(|status| LISTED.contains(status))?) },
        "show" | "view" => Action::Show { id: rest()? },
        "assign" => id_and_text().map(|(id, assignee)| Action::Assign { id, assignee })?,
        "dep" | "depends" | "after" => match words {
            [id, dependency_id] => Action::Dep { id: (*id).to_owned(), dependency_id: (*dependency_id).to_owned() },
            _ => return None,
        },
        "limits" | "limit" => match words {
            [] => Action::Limits { change: None },
            [key, value] if value.bytes().all(|byte| byte.is_ascii_digit()) => {
                let key = match &*key.to_ascii_lowercase() {
                    "global" => "global",
                    "assignee" | "perassignee" => "perAssignee",
                    "conversation" | "perconversation" => "perConversation",
                    _ => return None,
                };
                Action::Limits { change: Some((key, value.parse().ok()?)) }
            }
            _ => return None,
        },
        "worktree" => {
            let [id, place @ ..] = words else { return None };
            if place.len() > 2 {
                return None;
            }
            let named = |index: usize| place.get(index).map(|name| (*name).to_owned());
            let workspace = BoardTaskWorkspace { mode: BoardTaskWorkspaceMode::Worktree, path: named(0), branch: named(1) };
            Action::Workspace { id: (*id).to_owned(), workspace }
        }
        "workspace" => {
            let [id, mode, path @ ..] = words else { return None };
            let path = Some(path.join(" ")).filter(|path| !path.is_empty());
            Action::Workspace { id: (*id).to_owned(), workspace: BoardTaskWorkspace { mode: BoardTaskWorkspaceMode::from_name(mode)?, path, branch: None } }
        }
        "heartbeat" | "ping" => id_and_note().map(|(id, note)| Action::Heartbeat { id, note })?,
        "recover" => match rest() {
            None => Action::Recover { older_than_minutes: None },
            Some(rest) => {
                // `Number(rest)`
                let minutes = z::coerce_number().ok(&Value::String(rest)).and_then(|minutes| minutes.as_f64());
                Action::Recover { older_than_minutes: Some(minutes.filter(|minutes| minutes.is_finite() && *minutes >= 0.0)?) }
            }
        },
        "ready" => Action::Ready { id: rest()? },
        "start" => Action::Start { id: rest()? },
        "run" => Action::Run { id: rest()? },
        "fail" | "failed" => id_and_text().map(|(id, reason)| Action::Fail { id, reason })?,
        "runs" | "history" => Action::Runs { id: rest()? },
        "block" => id_and_text().map(|(id, reason)| Action::Block { id, reason })?,
        "unblock" => Action::Unblock { id: rest()? },
        "done" | "finish" | "complete" => id_and_note().map(|(id, summary)| Action::Done { id, summary })?,
        "review" => {
            let [id, switch, reviewer @ ..] = words else { return None };
            let required = match &*switch.to_ascii_lowercase() {
                "on" => true,
                "off" => false,
                _ => return None,
            };
            if reviewer.len() > 1 {
                return None;
            }
            Action::Review { id: (*id).to_owned(), required, reviewer: reviewer.first().map(|name| (*name).to_owned()) }
        }
        "approve" => Action::Approve { id: rest()? },
        "reject" => id_and_text().map(|(id, reason)| Action::Reject { id, reason })?,
        _ => return None,
    })
}

/// `BOARD_STATUSES`: `triage` and `scheduled` are missing there.
const LISTED: [BoardTaskStatus; 7] = [
    BoardTaskStatus::Todo,
    BoardTaskStatus::Ready,
    BoardTaskStatus::Running,
    BoardTaskStatus::Review,
    BoardTaskStatus::Blocked,
    BoardTaskStatus::Done,
    BoardTaskStatus::Archived,
];

fn render_board_usage(locale: Locale) -> String {
    host_t!(
        locale,
        "用法: /board [list|add|plan|desc|accept|priority|labels|check|assign|dep|limits|worktree|workspace|heartbeat|recover|review|approve|reject|ready|run|start|fail|runs|block|unblock|done]"
    )
}

/// `value ? prefix + value : ""`
fn part(prefix: &str, value: Option<&str>) -> String {
    value.filter(|value| !value.is_empty()).map(|value| format!("{prefix}{value}")).unwrap_or_default()
}

/// The names, or `none`.
fn listed(names: &[String]) -> String {
    if names.is_empty() { "none".to_owned() } else { names.join(", ") }
}

fn render_task_line(task: &BoardTaskRecord) -> String {
    let assignee = part(" @", task.assignee.as_deref());
    let dependencies = part(" deps:", Some(&task.dependencies.join(",")));
    format!("[{}] {} {}{assignee}{dependencies}", task.status.as_str(), task.id, task.title)
}

fn render_task_list(tasks: &[BoardTaskRecord], locale: Locale) -> String {
    if tasks.is_empty() {
        return host_t!(locale, "当前 Board 还没有任务。用 /board add <任务> 添加。");
    }
    tasks.iter().map(render_task_line).collect::<Vec<_>>().join("\n")
}

fn render_task_detail(task: &BoardTaskRecord, locale: Locale) -> String {
    let reviewer = task.review.reviewer.as_deref().unwrap_or("required");
    let workspace = task.workspace.as_ref().map_or_else(
        || "default".to_owned(),
        |workspace| format!("{}{}{}", workspace.mode.as_str(), part(" ", workspace.path.as_deref()), part(" branch:", workspace.branch.as_deref())),
    );
    let mut lines = vec![format!("{}: {}", task.id, task.title)];
    let mut line = |label: &str, value: &str| lines.push(format!("{} {value}", host_t!(locale, label)));
    line("状态:", task.status.as_str());
    line("优先级:", task.priority.as_str());
    line("负责人:", task.assignee.as_deref().unwrap_or("none"));
    line("标签:", &listed(&task.labels));
    line("复核:", if task.review.required { reviewer } else { "off" });
    line("依赖:", &listed(&task.dependencies));
    line("工作区:", &workspace);
    let filled = |text: &Option<String>| text.clone().filter(|text| !text.is_empty());
    if let Some(description) = filled(&task.description) {
        line("描述:", &description);
    }
    if !task.acceptance_criteria.is_empty() {
        line("完成标准:", &task.acceptance_criteria.join(" | "));
    }
    if !task.checklist.is_empty() {
        let item = |item: &BoardChecklistItem| format!("{}{}:{}", if item.done { "x" } else { " " }, item.id, item.text);
        line("清单:", &task.checklist.iter().map(item).collect::<Vec<_>>().join(" | "));
    }
    if let Some(reason) = filled(&task.blocked_reason) {
        line("阻塞:", &reason);
    }
    if let Some(summary) = filled(&task.summary) {
        line("总结:", &summary);
    }
    lines.push(format!("{} {}", host_t!(locale, "来源:"), task.created_by.conversation_key()));
    lines.join("\n")
}

fn render_board_limits(limits: &BoardWipLimits) -> String {
    format!(
        "WIP limits: global={}, perAssignee={}, perConversation={}",
        number_text(limits.global),
        number_text(limits.per_assignee),
        number_text(limits.per_conversation)
    )
}

fn render_task_runs(task: &BoardTaskRecord, locale: Locale) -> String {
    if task.runs.is_empty() {
        return host_t!(locale, "{0} 还没有 run。", &task.id);
    }
    let runs = task.runs.iter().map(|run| {
        let detail = run.error.as_deref().or(run.summary.as_deref());
        format!("[{}] {}{}", run.status.as_str(), run.id, part(" ", detail))
    });
    std::iter::once(format!("{} runs:", task.id)).chain(runs).collect::<Vec<_>>().join("\n")
}

fn render_invalid_task_id(locale: Locale) -> String {
    host_t!(locale, "任务 ID 无效，应类似 B1。")
}

fn render_task_not_found(id: &str, locale: Locale) -> String {
    host_t!(locale, "未找到任务 {0}。", id)
}

fn ids(tasks: &[BoardTaskRecord]) -> Vec<&str> {
    tasks.iter().map(|task| task.id.as_str()).collect()
}

fn render_plan_created(tasks: &[BoardTaskRecord], locale: Locale) -> String {
    let heading = host_t!(locale, "已创建计划: {0}", ids(tasks).join(", "));
    std::iter::once(heading).chain(tasks.iter().map(render_task_line)).collect::<Vec<_>>().join("\n")
}

fn render_workspace_updated(task: &BoardTaskRecord, locale: Locale) -> String {
    let detail = task.workspace.as_ref().map_or_else(
        || "default".to_owned(),
        |workspace| format!("{}{}{}", workspace.mode.as_str(), part(" ", workspace.path.as_deref()), part(" branch=", workspace.branch.as_deref())),
    );
    host_t!(locale, "工作区 {0}: {1}", &task.id, detail)
}

/// `text`, with the tasks that became ready on a line of its own.
fn with_promoted(text: String, promoted_task_ids: &[String], locale: Locale) -> String {
    if promoted_task_ids.is_empty() {
        return text;
    }
    format!("{text}\n{}", host_t!(locale, "已推进: {0}", promoted_task_ids.join(", ")))
}

fn render_board_run_prompt(task: &BoardTaskRecord, locale: Locale) -> String {
    let mut lines = vec![host_t!(locale, "你正在执行 Board 任务 {0}。", &task.id), String::new(), host_t!(locale, "标题：{0}", &task.title)];
    if let Some(description) = task.description.as_deref().filter(|description| !description.is_empty()) {
        lines.push(host_t!(locale, "描述：{0}", description));
    }
    lines.push(host_t!(locale, "优先级：{0}", task.priority.as_str()));
    if let Some(workspace) = &task.workspace {
        lines.push(host_t!(locale, "工作区：{0}{1}", workspace.mode.as_str(), part(" ", workspace.path.as_deref())));
    }
    if !task.labels.is_empty() {
        lines.push(host_t!(locale, "标签：{0}", task.labels.join(", ")));
    }
    if !task.acceptance_criteria.is_empty() {
        lines.push(host_t!(locale, "完成标准："));
        lines.extend(task.acceptance_criteria.iter().map(|criterion| format!("- {criterion}")));
    }
    if !task.checklist.is_empty() {
        lines.push(host_t!(locale, "清单："));
        lines.extend(task.checklist.iter().map(|item| format!("- [{}] {} {}", if item.done { "x" } else { " " }, item.id, item.text)));
    }
    lines.push(String::new());
    lines.push(host_t!(locale, "请完成这张卡，并返回结果摘要、关键改动、产物路径或阻塞原因。不要直接修改 Board 状态。"));
    lines.join("\n")
}

fn clip_board_run_summary(text: &str) -> String {
    let text = trim(text);
    if len16(text) <= 1800 { text.to_owned() } else { format!("{}...", head16(text, 1800)) }
}

struct BoardRun {
    task: BoardTaskRecord,
    /// `mini` or `agent`
    target_kind: &'static str,
    target_name: String,
    promoted_task_ids: Vec<String>,
    usage: Option<AdapterUsage>,
}

fn render_board_run_succeeded(run: &BoardRun, locale: Locale) -> String {
    let target = if run.target_kind == "mini" { format!("Mini Bus {}", run.target_name) } else { format!("Agent Bus {}", run.target_name) };
    let mut text = if run.task.status == BoardTaskStatus::Review {
        host_t!(locale, "已通过 {0} 执行 {1}，状态：进入复核。", target, &run.task.id)
    } else {
        host_t!(locale, "已通过 {0} 执行 {1}，状态：已完成。", target, &run.task.id)
    };
    let summary = clip_board_run_summary(run.task.summary.as_deref().unwrap_or(""));
    if !summary.is_empty() {
        text += &format!("\n\n{summary}");
    }
    with_promoted(text, &run.promoted_task_ids, locale)
}

fn changed() -> BoardMutationOptions {
    BoardMutationOptions::default()
}

struct Board<'a> {
    context: &'a CommandContext,
    locale: Locale,
    store: BoardService,
}

/// `false`: the message is no `/board` command.
pub async fn handle_board_core_command(context: &CommandContext) -> Res<bool> {
    let Some(action) = parse_board_command(&context.message.text) else { return Ok(false) };
    let board = Board { context, locale: context.locale, store: BoardService::new(&context.state_dir) };
    let kind = action.kind();
    if let Err(error) = board.run(action).await {
        let text = host_t!(board.locale, "Board 错误：{0}", error.message());
        board.reply("error", kind, text, obj! {}).await?;
    }
    Ok(true)
}

impl Board<'_> {
    /// `replyAndAudit`; the usage text belongs to no action.
    async fn reply(&self, outcome: &'static str, action: &str, text: String, rest: Value) -> Res {
        self.context.say(text.as_str()).await?;
        let mut metadata = obj! { "action" ?: (action != "usage" || outcome == "error").then_some(action) };
        if let (Value::Object(metadata), Value::Object(rest)) = (&mut metadata, rest) {
            metadata.extend(rest);
        }
        let handled = Handled { outcome, detail: Some(text), metadata: self.context.metadata("board", metadata) };
        append_update_handle_audit_event_best_effort(self.context, handled).await;
        Ok(())
    }

    /// The answer about one task.
    async fn done(&self, action: &str, text: String, task: &BoardTaskRecord, rest: Value) -> Res {
        self.reply("success", action, text, with_task(&task.id, rest)).await
    }

    fn actor(&self) -> BoardTaskActor {
        let message = &self.context.message;
        BoardTaskActor::new(message.chat_id, message.user_id, message.message_thread_id, &message.conversation_key)
    }

    async fn run(&self, action: BoardAction) -> Res {
        use BoardAction as Action;
        let (store, locale, kind) = (&self.store, self.locale, action.kind());
        match action {
            Action::Usage => self.reply("invalid", kind, render_board_usage(locale), obj! {}).await,
            Action::List { status } => {
                let text = render_task_list(&store.list_tasks(status).await?, locale);
                self.reply("success", kind, text, obj! { "status" ?: status.map(BoardTaskStatus::as_str) }).await
            }
            Action::Add { title } => {
                let task = store.create_task(BoardTaskInput::new(title, self.actor()), changed()).await?;
                self.done(kind, host_t!(locale, "已创建 {0}: {1}", &task.id, &task.title), &task, obj! {}).await
            }
            Action::Plan { goal } => self.plan(&goal).await,
            Action::Desc { id, description } => {
                let update = BoardTaskCardUpdate { description: Some(description), ..BoardTaskCardUpdate::default() };
                let task = store.update_task_card(&id, update, changed()).await?;
                self.done(kind, format!("Updated {} description", task.id), &task, obj! {}).await
            }
            Action::Accept { id, criterion } => {
                let task = store.append_acceptance_criterion(&id, &criterion, changed()).await?;
                self.done(kind, format!("Updated {} acceptance criteria", task.id), &task, obj! {}).await
            }
            Action::Priority { id, priority } => {
                let update = BoardTaskCardUpdate { priority: Some(priority), ..BoardTaskCardUpdate::default() };
                let task = store.update_task_card(&id, update, changed()).await?;
                let priority = task.priority.as_str();
                self.done(kind, format!("Set {} priority to {priority}", task.id), &task, obj! { "priority": priority }).await
            }
            Action::Labels { id, labels } => {
                let update = BoardTaskCardUpdate { labels: Some(labels), ..BoardTaskCardUpdate::default() };
                let task = store.update_task_card(&id, update, changed()).await?;
                self.done(kind, format!("Updated {} labels: {}", task.id, listed(&task.labels)), &task, obj! { "labels": task.labels }).await
            }
            Action::CheckAdd { id, text } => {
                let task = store.append_checklist_item(&id, &text, changed()).await?;
                self.done("check-add", format!("Added checklist item to {}", task.id), &task, obj! {}).await
            }
            Action::CheckDone { id, checklist_item_id, done } => {
                let task = store.set_checklist_item_done(&id, &checklist_item_id, done, changed()).await?;
                let text = format!("Updated {} checklist {checklist_item_id}", task.id);
                self.done("check", text, &task, obj! { "checklistItemId": checklist_item_id, "done": done }).await
            }
            Action::Show { id } => self.show(kind, &id, render_task_detail).await,
            Action::Runs { id } => self.show(kind, &id, render_task_runs).await,
            Action::Assign { id, assignee } => {
                let task = store.assign_task(&id, &assignee, changed()).await?;
                let assignee = task.assignee.as_deref();
                let text = format!("Assigned {} to {}", task.id, assignee.unwrap_or("undefined"));
                self.done(kind, text, &task, obj! { "assignee" ?: assignee }).await
            }
            Action::Dep { id, dependency_id } => {
                let task = store.add_dependency(&id, &dependency_id, changed()).await?;
                let text = format!("{} depends on {}", task.id, task.dependencies.join(", "));
                self.done(kind, text, &task, obj! { "dependencies": task.dependencies }).await
            }
            Action::Limits { change: Some((key, value)) } if value <= 0.0 => {
                let text = host_t!(locale, "WIP limit 必须是正整数。");
                self.reply("invalid", kind, text, obj! { "key": key, "value": value }).await
            }
            Action::Limits { change } => {
                let limits = match change {
                    None => store.get_limits().await?,
                    Some((key, value)) => {
                        let of = |name: &str| (name == key).then_some(value);
                        let patch = BoardWipLimitsPatch { global: of("global"), per_assignee: of("perAssignee"), per_conversation: of("perConversation") };
                        store.set_limits(patch, changed()).await?
                    }
                };
                self.reply("success", kind, render_board_limits(&limits), obj! { "limits": limits.to_value() }).await
            }
            Action::Workspace { id, workspace } => {
                let task = store.set_task_workspace(&id, workspace, changed()).await?;
                let workspace = task.workspace.as_ref().map(BoardTaskWorkspace::to_value);
                self.done(kind, render_workspace_updated(&task, locale), &task, obj! { "workspace" ?: workspace }).await
            }
            Action::Heartbeat { id, note } => {
                let task = store.heartbeat_task(&id, note.as_deref(), None, changed()).await?;
                self.done(kind, host_t!(locale, "已记录 {0} heartbeat", &task.id), &task, obj! {}).await
            }
            Action::Recover { older_than_minutes } => {
                let minutes = older_than_minutes.unwrap_or(15.0);
                let input = RecoverStaleRunsInput { older_than_ms: minutes * 60.0 * 1000.0, ..RecoverStaleRunsInput::default() };
                let recovered = store.recover_stale_runs(input).await?;
                let text = if recovered.is_empty() {
                    host_t!(locale, "没有发现卡住的 Board run。")
                } else {
                    host_t!(locale, "已恢复卡住的 Board run: {0}", ids(&recovered).join(", "))
                };
                self.reply("success", kind, text, obj! { "boardTaskIds": ids(&recovered), "olderThanMinutes": minutes }).await
            }
            Action::Ready { id } => {
                let result = store.mark_ready(&id, changed()).await?;
                let (task, unmet) = (result.task, result.unmet_dependencies);
                let (outcome, text) = if unmet.is_empty() {
                    ("success", format!("Ready {}", task.id))
                } else {
                    ("reply", host_t!(locale, "{0} 还不能 ready，未完成依赖: {1}", &task.id, unmet.join(", ")))
                };
                self.reply(outcome, kind, text, with_task(&task.id, obj! { "unmetDependencies": unmet })).await
            }
            Action::Start { id } => {
                let task = store.start_task(&id, changed()).await?;
                self.done(kind, format!("Started {}", task.id), &task, last_run(&task)).await
            }
            Action::Run { id } => self.run_task(&id).await,
            Action::Fail { id, reason } => {
                let task = store.fail_task(&id, &reason, changed()).await?;
                self.done(kind, format!("Failed {}: {}", task.id, reason_of(&task)), &task, last_run(&task)).await
            }
            Action::Block { id, reason } => {
                let task = store.block_task(&id, &reason, changed()).await?;
                self.done(kind, format!("Blocked {}: {}", task.id, reason_of(&task)), &task, obj! {}).await
            }
            Action::Review { id, required, reviewer } => {
                let task = store.set_review_gate(&id, BoardReviewInput { required, reviewer }, changed()).await?;
                let review = if task.review.required { task.review.reviewer.as_deref().unwrap_or("on") } else { "off" };
                self.done(kind, format!("Review {}: {review}", task.id), &task, obj! { "review": task.review.to_value() }).await
            }
            Action::Approve { id } => {
                let result = store.approve_task(&id, changed()).await?;
                let text = with_promoted(format!("Approved {}", result.task.id), &result.promoted_task_ids, locale);
                self.done(kind, text, &result.task, obj! { "promotedTaskIds": result.promoted_task_ids }).await
            }
            Action::Reject { id, reason } => {
                let task = store.reject_task(&id, &reason, changed()).await?;
                self.done(kind, format!("Rejected {}: {}", task.id, reason_of(&task)), &task, obj! {}).await
            }
            Action::Unblock { id } => {
                let result = store.unblock_task(&id, changed()).await?;
                let (task, unmet) = (result.task, result.unmet_dependencies);
                let text =
                    if unmet.is_empty() { format!("Unblocked {}; ready", task.id) } else { format!("{} unblocked; waiting on {}", task.id, unmet.join(", ")) };
                self.done(kind, text, &task, obj! { "unmetDependencies": unmet }).await
            }
            Action::Done { id, summary } => {
                let result = store.complete_task(&id, summary.as_deref(), changed()).await?;
                let task = &result.task;
                let text = if task.status == BoardTaskStatus::Review {
                    host_t!(locale, "已提交复核 {0}", &task.id)
                } else {
                    host_t!(locale, "已完成 {0}", &task.id)
                };
                let metadata = obj! { "boardTaskStatus": task.status.as_str(), "promotedTaskIds": result.promoted_task_ids };
                self.done(kind, with_promoted(text, &result.promoted_task_ids, locale), task, metadata).await
            }
        }
    }

    async fn show(&self, action: &str, id: &str, render: fn(&BoardTaskRecord, Locale) -> String) -> Res {
        let Some(id) = normalize_board_task_id(id) else {
            return self.reply("invalid", action, render_invalid_task_id(self.locale), obj! {}).await;
        };
        let (outcome, text) = match self.store.get_task(&id).await? {
            Some(task) => ("success", render(&task, self.locale)),
            None => ("invalid", render_task_not_found(&id, self.locale)),
        };
        self.reply(outcome, action, text, with_task(&id, obj! {})).await
    }

    /// Lets the engine split a goal into tasks.
    async fn plan(&self, goal: &str) -> Res {
        let turn = self.context.turn(render_board_plan_prompt(goal, self.locale.as_str()));
        let result = self.context.run(turn).await?.response;
        let plan = BoardPlanInput { created_by: self.actor(), tasks: parse_board_plan_output(&result.text)? };
        let tasks = self.store.create_plan(plan, changed()).await?;
        self.reply("success", "plan", render_plan_created(&tasks, self.locale), obj! { "boardTaskIds": ids(&tasks) }).await
    }

    async fn run_task(&self, id: &str) -> Res {
        let (context, locale) = (self.context, self.locale);
        if maybe_reply_with_budget_exhausted(context).await? {
            return Ok(());
        }
        let ran = async {
            let run = self.execute(id).await?;
            if run.usage.is_some() {
                record_turn_usage_and_budget_audit(context, run.usage.as_ref()).await?;
            }
            let metadata = obj! {
                "runId" ?: run.task.runs.last().map(|run| run.id.as_str()),
                "targetKind": run.target_kind,
                "targetName": run.target_name.as_str(),
                "promotedTaskIds": run.promoted_task_ids,
            };
            self.done("run", render_board_run_succeeded(&run, locale), &run.task, metadata).await
        };
        if let Err(error) = ran.await {
            let id = normalize_board_task_id(id).unwrap_or_else(|| id.to_owned());
            let text = host_t!(locale, "执行失败 {0}：{1}", &id, error.message());
            self.reply("error", "run", text, with_task(&id, obj! {})).await?;
        }
        Ok(())
    }

    /// `runBoardTask`: hands a ready task to its assignee and records the end.
    async fn execute(&self, id: &str) -> Res<BoardRun> {
        let context = self.context;
        let Some(task) = self.store.get_task(id).await? else {
            match normalize_board_task_id(id) {
                Some(id) => bail!("board task not found: {id}"),
                None => bail!("invalid board task id: {id}"),
            }
        };
        if task.status != BoardTaskStatus::Ready {
            bail!("board task {} must be ready before run (current: {})", task.id, task.status.as_str());
        }
        let Some(assignee) = task.assignee.as_deref().filter(|assignee| !assignee.is_empty()) else { bail!("board task {} has no assignee", task.id) };

        let peer = MiniBusStore::new(&context.state_dir).get_peer(context.message.chat_id, assignee).await?;
        match &peer {
            Some(peer) if peer.conversation_key() == context.message.conversation_key => {
                bail!("board task {} cannot run on the current topic", task.id)
            }
            Some(_) => {}
            None => self.assert_agent_bus_assignee(&task.id, assignee).await?,
        }

        let prompt = render_board_run_prompt(&task, self.locale);
        let started = self.store.start_ready_task(&task.id, changed()).await?;
        let Some(run_id) = started.runs.last().map(|run| run.id.clone()).filter(|id| !id.is_empty()) else {
            bail!("board task {} started without a run id", task.id)
        };
        let ran = async {
            let (text, usage) = match &peer {
                Some(peer) => self.run_mini_task(peer, &task, prompt).await?,
                None => (context.delegate(context.delegation(assignee, prompt)).await?.text, None),
            };
            if trim(&text).is_empty() {
                bail!("board task {} returned an empty response", task.id);
            }
            let Some(completion) = self.store.complete_running_run(&task.id, &run_id, Some(&text), changed()).await? else {
                bail!("board task {} run {run_id} is no longer running", task.id)
            };
            Ok(BoardRun {
                task: completion.task,
                target_kind: if peer.is_some() { "mini" } else { "agent" },
                target_name: assignee.to_owned(),
                promoted_task_ids: completion.promoted_task_ids,
                usage,
            })
        };
        match ran.await {
            Err(error) => {
                self.store.fail_running_run(&task.id, &run_id, error.message(), changed()).await?;
                Err(error)
            }
            done => done,
        }
    }

    async fn assert_agent_bus_assignee(&self, task_id: &str, assignee: &str) -> Res {
        if assignee == self.context.instance_name {
            bail!("board task {task_id} cannot be delegated to the current instance");
        }
        let config = load_bus_config(&self.context.state_dir).await;
        if !config.is_some_and(|config| is_peer_allowed(&config, assignee)) {
            bail!("board task {task_id} assignee {assignee} is not a Mini Bus peer or allowed Agent Bus instance");
        }
        Ok(())
    }

    async fn run_mini_task(&self, peer: &MiniBusPeerRecord, task: &BoardTaskRecord, prompt: String) -> Res<(String, Option<AdapterUsage>)> {
        let mut turn = self.context.bus_turn(prompt);
        turn.chat_id = peer.chat_id();
        turn.message_thread_id = peer.message_thread_id();
        turn.conversation_key = Some(peer.conversation_key().to_owned());
        if let Some(path) = task.workspace.as_ref().and_then(|workspace| workspace.path.clone()) {
            turn.workspace_override = Some(path);
        }
        let result = self.context.run_queued(peer.conversation_key(), turn).await?.response;
        Ok((result.text, result.usage))
    }
}

/// `{ boardTaskId, ...rest }`
fn with_task(id: &str, rest: Value) -> Value {
    let mut metadata = obj! { "boardTaskId": id };
    if let (Value::Object(metadata), Value::Object(rest)) = (&mut metadata, rest) {
        metadata.extend(rest);
    }
    metadata
}

fn last_run(task: &BoardTaskRecord) -> Value {
    obj! { "runId" ?: task.runs.last().map(|run| run.id.as_str()) }
}

fn reason_of(task: &BoardTaskRecord) -> &str {
    task.blocked_reason.as_deref().unwrap_or("undefined")
}
