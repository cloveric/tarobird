//! `/goal`: a task the engine pursues by itself over many turns.
mod pursuit;

use std::rc::Rc;

use tb_config::instance_config::{InstanceConfig, load_instance_config};
use tb_core_api::{BridgeUpdateGoal, GoalScope, ServiceRuntime};
use tb_engine_api::{Engine, GoalStatus, GoalWatchMode, IsCurrentSession, Locale, ThreadGoal};
use tb_js::path::join;
use tb_js::string::trim;
use tb_js::{Deferred, Promise, Res, number};
use tb_locale::core_locale::resolve_core_locale;
use tb_locale::host_t;
use tb_media::message_normalizer::NormalizedBridgeMessage;
use tb_runtime::conversation_resume::{resolve_conversation_resume, session_resume};
use tb_state::session_store::{ResumeState, SessionStore};

use self::pursuit::{Pursuit, PursuitInput};
use super::CommandInput;
use super::parse::{GoalCommand, GoalProblem, parse_core_goal_command};
use super::reply::send_command_markdown;

fn render_core_goal(goal: &ThreadGoal, locale: Locale) -> String {
    let budget = match goal.token_budget {
        None => host_t!(locale, "预算：不限制（未设置 token 上限）"),
        Some(budget) => host_t!(locale, "预算：{0} token", budget),
    };
    // `Math.round`
    let seconds = number::round(goal.time_used_seconds);
    let usage = if goal.usage_scope.as_deref() == Some("unavailable") {
        host_t!(locale, "目标用量：此主机暂无法统计")
    } else if goal.tokens_used == 0 && seconds == 0.0 {
        host_t!(locale, "Goal 用量：尚未产生统计")
    } else {
        host_t!(locale, "Goal 用量：{0} tokens，{1} 秒", goal.tokens_used, tb_js::json::number_text(seconds))
    };
    let base = host_t!(locale, "目标：{0}\n状态：{1}\n{2}\n{3}", &goal.objective, goal.status.as_str(), budget, usage);
    if goal.usage_scope.as_deref() == Some("nativeGoalTurns") {
        format!("{base}\n{}", host_t!(locale, "仅统计目标轮次已上报的 token；不含普通聊天、后台及子任务。"))
    } else {
        base
    }
}

fn render_invalid_core_goal_command(problem: GoalProblem, locale: Locale) -> String {
    match problem {
        GoalProblem::TooLong => host_t!(locale, "原生目标最多支持 4,000 个字符。"),
        GoalProblem::InvalidControl => {
            host_t!(locale, "请直接使用 /goal pause 或 /goal resume；修改目标或预算请用 /goal edit。")
        }
        GoalProblem::MissingObjective => {
            host_t!(locale, "请写目标，例如：/goal 写发布说明；如需限额，用 /goal --budget 50000 写发布说明。")
        }
        GoalProblem::InvalidBudget => host_t!(locale, "无效的 /goal token 预算。用法：--budget 50000 或 -b 50k。"),
    }
}

/// The text with which Claude, Antigravity or OpenCode gets the command.
fn to_native_core_goal_command_text(action: &GoalCommand, command_text: &str, engine: Engine) -> String {
    match action {
        GoalCommand::Status => "/goal".to_owned(),
        GoalCommand::Clear => "/goal clear".to_owned(),
        GoalCommand::Pause if engine == Engine::Opencode => "/goal pause".to_owned(),
        GoalCommand::Resume if engine == Engine::Opencode => "/goal resume".to_owned(),
        GoalCommand::Set { objective, token_budget: None, .. } => format!("/goal {objective}"),
        GoalCommand::Set { objective, token_budget: Some(budget), .. } => {
            let name = match engine {
                Engine::Antigravity => "Antigravity",
                Engine::Opencode => "OpenCode",
                _ => "Claude",
            };
            format!("/goal {objective}\n\n[Bridge note: 用户请求 token 预算：{budget} tokens。原生 {name} goal 可能只会把它当作指导，而不是强制预算。]")
        }
        _ => trim(command_text).to_owned(),
    }
}

fn render_core_goal_edit(goal: &ThreadGoal, locale: Locale) -> String {
    host_t!(
        locale,
        "{0}\n\n使用 /goal edit <新目标>、/goal edit --budget 50000 或 /goal edit --unbounded。修改会保留已用量，暂停的目标不会自动恢复；继续执行请用 /goal resume。",
        render_core_goal(goal, locale)
    )
}

/// Serialize goal control transactions, never the autonomous pursuit itself.
/// The command runs to its end even if the caller is gone.
pub async fn with_core_goal_command_lock<T: Clone + 'static>(runtime: &ServiceRuntime, key: &str, run: impl Future<Output = Res<T>> + 'static) -> Res<T> {
    let (locks, key) = (runtime.goal_command_locks.clone(), key.to_owned());
    let previous = locks.get(&key);
    let done = Deferred::<()>::new();
    let own = done.promise();
    locks.set(key.as_str(), own.clone());
    let operation = Promise::start(async move {
        if let Some(previous) = previous {
            let _ = previous.await;
        }
        let result = run.await;
        done.resolve(());
        if locks.get(&key).is_some_and(|last| last.same(&own)) {
            locks.delete(&key);
        }
        result
    });
    operation.await
}

/// Existing-goal controls share authorization with normal input, but need no
/// model turn. Never prepare/rebind an App conversation while its turn runs.
pub async fn try_handle_core_goal_control_before_queue(input: &CommandInput, normalized: &NormalizedBridgeMessage, text: &str) -> Res<bool> {
    let (runtime, key) = (input.runtime.clone(), normalized.conversation_key.clone());
    let (mut input, normalized, text) = (input.clone(), normalized.clone(), text.to_owned());
    with_core_goal_command_lock(&runtime, &key, async move {
        let config = load_instance_config(&input.state_dir).await;
        let action = parse_core_goal_command(&text, config.engine);
        if config.engine == Engine::Opencode {
            use tb_engine_api::LiveGoalAction;
            let control = match action {
                Some(GoalCommand::Status | GoalCommand::Resume) => LiveGoalAction::Status,
                Some(GoalCommand::Pause) => LiveGoalAction::Pause,
                Some(GoalCommand::Clear) => LiveGoalAction::Clear,
                _ => return Ok(false),
            };
            if !input.channel.can_steer_conversation(&normalized.chat_id).await? {
                return Ok(false);
            }
            let Some(run) = input.runtime.active_runs.get(&normalized.conversation_key) else { return Ok(false) };
            let handler = run.live_goal.borrow().clone();
            let Some(answer) = handler.and_then(|handle| handle(control)) else { return Ok(false) };
            send_command_markdown(&input, &normalized, "/goal", &answer.await?).await?;
            return Ok(true);
        }
        let Some(action) = action.filter(|action| retains_native_goal(config.engine) && !matches!(action, GoalCommand::Set { .. })) else {
            return Ok(false);
        };
        let (channel, chat_id) = (input.channel.clone(), normalized.chat_id.clone());
        let current: IsCurrentSession = Rc::new(move || {
            let (channel, chat_id) = (channel.clone(), chat_id.clone());
            Box::pin(async move { channel.can_steer_conversation(&chat_id).await })
        });
        if !current().await? {
            return Ok(false);
        }
        let session = SessionStore::new(&join(&[&input.state_dir, "session.json"])).find_by_conversation_key_safe(&normalized.conversation_key).await?;
        let legacy = config.resume.as_ref().map(session_resume);
        let resume = if session.warning.is_some() { None } else { resolve_conversation_resume(session.record.as_ref(), legacy.as_ref()) };
        if !current().await? {
            return Ok(false);
        }
        input.is_current_goal_session = Some(current);
        let locale = resolve_core_locale(&input.state_dir).await;
        let call = GoalCall { input, normalized, config, resume, locale };
        Ok(matches!(call.apply(action, &text).await?, GoalOutcome::Handled))
    })
    .await
}

/// Codex and OMP keep a goal that ended or was stopped, for status, edit and
/// resume.
fn retains_native_goal(engine: Engine) -> bool {
    matches!(engine, Engine::Codex | Engine::Omp)
}

#[derive(Clone)]
pub(super) enum GoalOutcome {
    Handled,
    /// The engine gets this text as an ordinary turn.
    Forward {
        text: String,
        objective: Option<String>,
    },
}

/// `resume` replaces the one of the settings.
pub(super) async fn handle_core_goal_command(
    input: &CommandInput,
    normalized: &NormalizedBridgeMessage,
    config: InstanceConfig,
    resume: Option<ResumeState>,
    action: GoalCommand,
    command_text: &str,
    locale: Locale,
) -> Res<GoalOutcome> {
    let call = GoalCall { input: input.clone(), normalized: normalized.clone(), config, resume, locale };
    let text = command_text.to_owned();
    with_core_goal_command_lock(&input.runtime, &normalized.conversation_key, async move { call.apply(action, &text).await }).await
}

/// One goal command while it holds the lock of its conversation.
struct GoalCall {
    input: CommandInput,
    normalized: NormalizedBridgeMessage,
    config: InstanceConfig,
    resume: Option<ResumeState>,
    locale: Locale,
}

impl GoalCall {
    async fn answer(&self, text: &str) -> Res<GoalOutcome> {
        send_command_markdown(&self.input, &self.normalized, "/goal", text).await?;
        Ok(GoalOutcome::Handled)
    }

    fn scope(&self) -> GoalScope {
        let folder = self.input.workspace_override.clone().or_else(|| self.resume.as_ref().map(|resume| resume.workspace_path.clone()));
        let folder = folder.or_else(|| self.normalized.workspace_override.clone()).or_else(|| self.config.workspace_path.clone());
        GoalScope {
            chat_id: self.normalized.bridge_chat_id,
            user_id: Some(self.normalized.bridge_user_id),
            chat_type: Some(self.normalized.bridge_chat_type.as_str().to_owned()),
            conversation_key: Some(self.normalized.conversation_key.clone()),
            workspace_override: folder,
            session_id: None,
            is_current_session: self.input.is_current_goal_session.clone(),
        }
    }

    async fn apply(&self, action: GoalCommand, command_text: &str) -> Res<GoalOutcome> {
        let (engine, locale) = (self.config.engine, self.locale);
        if let GoalCommand::Invalid(problem) = action {
            return self.answer(&render_invalid_core_goal_command(problem, locale)).await;
        }
        if engine == Engine::Claude && matches!(action, GoalCommand::Set { token_budget: Some(_), .. }) {
            let text = "Claude 原生 /goal 不支持强制 token 预算，本次未启动目标。请去掉 --budget，使用 /goal <完成条件>；需要原生 token 限额时请使用 Codex。";
            return self.answer(&host_t!(locale, text)).await;
        }
        match engine {
            // Claude/Antigravity/OpenCode have a NATIVE /goal (autonomous multi-turn pursuit),
            // so we just forward "/goal <objective>" (or pause/resume/clear) as a normal engine
            // turn — no thread-goal API needed. Tag the turn with the objective so its run card
            // renders the 🎯 goal banner, matching the framing of the Codex goal card.
            Engine::Claude | Engine::Antigravity | Engine::Opencode => {
                let text = to_native_core_goal_command_text(&action, command_text, engine);
                let objective = if let GoalCommand::Set { objective, .. } = action { Some(objective) } else { None };
                return Ok(GoalOutcome::Forward { text, objective });
            }
            Engine::Kimi => {
                let text = "Kimi ACP 当前未提供 /goal 命令（真机返回 Unknown ACP command），bridge 不会把普通聊天伪装成 goal。请直接发送任务，或切换到 Codex、Claude 或 DeepSeek。";
                return self.answer(&host_t!(locale, text)).await;
            }
            // Pi has no goal mode and its adapter has no structured goal API. Without this the command either
            // threw or opened a run card that failed with a generic error.
            Engine::Pi => {
                let text = "Pi 没有 /goal 目标模式，本次没有启动任何任务，也没有改动目标。请直接发送任务；需要目标模式时请切换到 Codex、Claude 或 DeepSeek。";
                return self.answer(&host_t!(locale, text)).await;
            }
            Engine::CustomAcp => {
                return self.answer(&host_t!(locale, "自定义 ACP 暂不支持 /goal。请直接发送普通任务。")).await;
            }
            Engine::Codex | Engine::Omp | Engine::Deepseek => {}
        }
        // This engine starts goal turns by itself, outside the message turn that carries the group's folders.
        if matches!(action, GoalCommand::Set { .. } | GoalCommand::Resume) && !self.input.channel.group_workspaces(&self.normalized.chat_id).await?.is_empty() {
            let text = "本群使用多个项目文件夹，当前引擎的原生 /goal 只能使用主文件夹，因此没有启动。请直接发送任务，或在单文件夹对话中使用 /goal。";
            return self.answer(&host_t!(locale, text)).await;
        }
        match action {
            GoalCommand::Status => {
                let goal = self.input.bridge.get_thread_goal(self.scope()).await?.goal;
                let text = goal.map_or_else(|| host_t!(locale, "当前聊天没有活跃 goal。"), |goal| render_core_goal(&goal, locale));
                self.answer(&text).await
            }
            GoalCommand::Clear => self.clear().await,
            GoalCommand::Set { objective, token_budget, .. } => {
                self.start(PursuitInput { mode: GoalWatchMode::Replace, session_id: None, objective, token_budget }).await
            }
            control => self.control(control).await,
        }
    }

    async fn clear(&self) -> Res<GoalOutcome> {
        // If a goal WATCHER is actively pursuing this conversation's goal, abort it first
        // so it stops cleanly — its abort path clears the goal in the engine and flips the
        // run card to interrupted. Guard on goalWatch so a normal turn sharing the
        // activeRuns slot is NOT killed (nor falsely reported "cleared") by /goal clear.
        let active = self.input.runtime.active_runs.get(&self.normalized.conversation_key);
        if let Some(active) = active.filter(|active| !retains_native_goal(self.config.engine) && active.goal_watch.get()) {
            // End the PURSUIT specifically: abort_goal bypasses the stop routing that
            // would otherwise divert a plain abort() into an ordinary turn currently
            // running alongside the pursuit — /goal clear must kill the goal, never
            // that unrelated turn (which keeps running).
            active.abort_controller.abort_goal();
            return self.answer(&host_t!(self.locale, "已清除当前 goal。")).await;
        }
        let cleared = self.input.bridge.clear_thread_goal(self.scope(), false).await?;
        self.answer(&host_t!(self.locale, if cleared { "已清除当前 goal。" } else { "当前聊天没有可清除的 goal。" })).await
    }

    /// Pause, resume or edit the goal the conversation has.
    async fn control(&self, action: GoalCommand) -> Res<GoalOutcome> {
        let locale = self.locale;
        let bridge = &self.input.bridge;
        let Some(goal) = bridge.get_thread_goal(self.scope()).await?.goal else {
            return self.answer(&host_t!(locale, "当前聊天没有可控制的目标。")).await;
        };
        if matches!(action, GoalCommand::Edit { objective: None, token_budget: None }) {
            return self.answer(&render_core_goal_edit(&goal, locale)).await;
        }
        if let Some(is_current) = &self.input.is_current_goal_session
            && !is_current().await?
        {
            return self.answer(&host_t!(locale, "所选会话已变化，请为当前会话重新发送目标命令。")).await;
        }
        let runs = &self.input.runtime.active_runs;
        let active = runs.get(&self.normalized.conversation_key);
        let watched = active.as_ref().is_some_and(|active| active.goal_watch.get());
        if matches!(action, GoalCommand::Resume) && !watched && self.input.create_run_card.is_some() {
            // Register an observer before native resume. Never clear/recreate the goal.
            let session_id = Some(goal.thread_id);
            let token_budget = goal.token_budget;
            return self.start(PursuitInput { mode: GoalWatchMode::Resume, session_id, objective: goal.objective, token_budget }).await;
        }
        let mut update = BridgeUpdateGoal { scope: GoalScope { session_id: Some(goal.thread_id), ..self.scope() }, ..BridgeUpdateGoal::default() };
        match action {
            GoalCommand::Edit { objective, token_budget } => (update.objective, update.token_budget) = (objective, token_budget),
            GoalCommand::Pause => update.status = Some(GoalStatus::Paused),
            _ => update.status = Some(GoalStatus::Active),
        }
        let updated = bridge.update_thread_goal(update).await?.goal;
        if let (Some(goal), Some(active)) = (&updated, active)
            && runs.get(&self.normalized.conversation_key).is_some_and(|now| Rc::ptr_eq(&now, &active))
        {
            let show = active.update_goal_objective.borrow().clone();
            if let Some(show) = show {
                show(&goal.objective);
            }
        }
        self.show_updated(updated).await
    }

    async fn show_updated(&self, updated: Option<ThreadGoal>) -> Res<GoalOutcome> {
        let text = updated.map_or_else(|| host_t!(self.locale, "该目标已不存在。"), |goal| render_core_goal(&goal, self.locale));
        self.answer(&text).await
    }

    /// Live path: set the goal AND watch the structured runtime's autonomous pursuit,
    /// streaming progress into a run card. Codex and DeepSeek self-drive once the goal is set. The watch runs
    /// detached so the command returns immediately while the card updates in the
    /// background. Falls back to plain set-and-confirm when no card can be shown.
    async fn start(&self, pursuit: PursuitInput) -> Res<GoalOutcome> {
        if let Some(create_run_card) = &self.input.create_run_card
            && Pursuit::start(self, create_run_card, pursuit.clone()).await?
        {
            return Ok(GoalOutcome::Handled);
        }
        if pursuit.mode == GoalWatchMode::Resume {
            let scope = GoalScope { session_id: pursuit.session_id, ..self.scope() };
            let update = BridgeUpdateGoal { scope, status: Some(GoalStatus::Active), ..BridgeUpdateGoal::default() };
            return self.show_updated(self.input.bridge.update_thread_goal(update).await?.goal).await;
        }
        let goal = self.input.bridge.set_thread_goal(self.scope(), &pursuit.objective, Some(pursuit.token_budget)).await?.goal;
        let text = match goal {
            Some(goal) => host_t!(self.locale, "Goal 已设置。\n\n{0}", render_core_goal(&goal, self.locale)),
            None => host_t!(self.locale, "Goal 已设置。"),
        };
        self.answer(&text).await
    }
}
