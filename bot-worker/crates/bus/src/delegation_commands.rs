//! `src/core/shared/delegation-commands.ts`: `/ask`, `/fan`, `/chain`,
//! `/verify` and `/btw`.
use futures_util::future::join_all;
use tb_core_api::BusDelegateInput;
use tb_delivery::errors::{ErrorPhase, render_core_user_facing_error};
use tb_engine_api::Locale;
use tb_js::promise::LocalFuture;
use tb_js::string::{len16, trim};
use tb_js::{Res, hash, obj, re};
use tb_locale::host_t;
use tb_protocol::agent_bus::has_visible_agent_bus_text;
use tb_state::logical_session::SIDE_QUESTION_SESSION_PREFIX;

use crate::bus_config::{is_peer_allowed, load_bus_config};
use crate::delegation_plan::{DelegationPlan, parse_delegation_plan};
use crate::error_presentation::{bus_failure_detail, describe_bus_failure};
use crate::turn_bookkeeping::{CommandContext, maybe_reply_with_budget_exhausted, record_turn_usage_and_budget_audit};

fn render_non_empty_engine_text(text: &str, locale: Locale) -> String {
    match trim(text) {
        "" => host_t!(locale, "（引擎未返回文本）"),
        text => text.to_owned(),
    }
}

/// `parseBtwCommand`, `parseFanCommand`, `parseChainCommand` and
/// `parseVerifyCommand`: the command and its prompt.
fn parse_task_command(text: &str) -> Option<(String, String)> {
    let found = re!(r"^\/(btw|fan|chain|verify)(?:@\w+)?\s+([\s\S]+)$", "i").exec(trim(text))?;
    Some((found.at(1).to_lowercase(), trim(found.at(2)).to_owned()))
}

/// The Bot and the prompt for it.
fn parse_ask_command(text: &str) -> Option<(String, String)> {
    let found = re!(r"^\/ask(?:@\w+)?\s+(\S+)\s+([\s\S]+)$", "i").exec(trim(text))?;
    Some((found.at(1).to_owned(), trim(found.at(2)).to_owned()))
}

fn build_chain_stage_prompt(locale: Locale, original_prompt: &str, previous_instance: &str, previous_output: &str) -> String {
    host_t!(
        locale,
        "原始问题：{0}\n\n上一阶段（{1}）输出：\n{2}\n\n请在此基础上继续处理，并返回你的结果。",
        original_prompt,
        previous_instance,
        previous_output
    )
}

/// `length || undefined`
fn counted(length: usize) -> Option<usize> {
    (length > 0).then_some(length)
}

struct Delegation<'a> {
    context: &'a CommandContext,
    locale: Locale,
    /// Only supplied by the validated Hub dispatch, never by slash commands.
    agent_bus_members: Option<&'a [String]>,
}

/// `agent_bus_members` is only supplied by the validated Hub dispatch, never by
/// slash commands. `false`: the message is none of these commands.
pub async fn handle_delegation_core_command(context: &CommandContext, agent_bus_members: Option<&[String]>) -> Res<bool> {
    let locale = context.locale;
    let command = Delegation { context, locale, agent_bus_members };
    let text = trim(&context.message.text);

    if context.stopped() && re!(r"^\/(?:ask|fan|chain|verify|btw)(?:@\w+)?\s+", "i").test(text) {
        context.say(host_t!(locale, "协作已停止，任务未启动。")).await?;
        return Ok(true);
    }

    // Validate explicit task members before starting any local or delegated work.
    // The Bus still checks both sides' permissions at each actual request.
    let mut task_plan = None;
    if let Some(found) = re!(r"^\/(fan|chain|verify)(?:@\w+)?\s+([\s\S]+)$", "i").exec(text).filter(|found| found.at(2).starts_with("--bots=")) {
        let mode = found.at(1).to_lowercase();
        // An unfinished explicit selection has no task to authorise or dispatch.
        // Do not mislabel a missing goal as a permission failure.
        if re!(r"^--bots=\S+(?:\s+--)?\s*$").test(found.at(2)) {
            command.reply_usage(&mode).await?;
            return Ok(true);
        }
        task_plan = command.authorised_plan(&mode, found.at(2)).await;
        if task_plan.is_none() {
            context.say(host_t!(locale, "协作成员无效或尚未获准。请重新选择成员并检查协作权限；任务未启动。")).await?;
            return Ok(true);
        }
    }

    // Recognized but incomplete commands must not fall through to the model.
    // Inspect the goal after --bots parsing so selection syntax is not content.
    let ask = parse_ask_command(text);
    if let Some(found) = re!(r"^\/(ask|fan|chain|verify)(?:@\w+)?(?:\s+([\s\S]*))?$", "i").exec(text) {
        let mode = found.at(1).to_lowercase();
        let prompt = match (&*mode, &task_plan) {
            ("ask", _) => ask.as_ref().map(|(_, prompt)| prompt.as_str()),
            (_, Some(plan)) => Some(plan.prompt.as_str()),
            _ => found.get(2),
        };
        if !prompt.is_some_and(has_visible_agent_bus_text) {
            command.reply_usage(&mode).await?;
            return Ok(true);
        }
    }

    if let Some((target, prompt)) = ask {
        command.ask(&target, prompt).await?;
        return Ok(true);
    }
    let Some((mode, prompt)) = parse_task_command(text) else { return Ok(false) };
    let (prompt, targets) = match task_plan {
        Some(plan) => (plan.prompt, plan.targets),
        None => (prompt, None),
    };
    match &*mode {
        "btw" => command.btw(prompt).await?,
        "fan" => command.fan(prompt, targets).await?,
        "chain" => command.chain(prompt, targets).await?,
        _ => command.verify(prompt, targets).await?,
    }
    Ok(true)
}

struct FanResult {
    name: String,
    /// The text, or how the branch failed.
    result: Result<String, String>,
    stopped: bool,
}

impl Delegation<'_> {
    async fn reply_usage(&self, mode: &str) -> Res {
        let form = if mode == "ask" { host_t!(self.locale, "/ask <Bot> <任务>") } else { host_t!(self.locale, "/{0} <任务>", mode) };
        self.context.say(host_t!(self.locale, "用法：{0}。请填写任务内容；尚未启动协作。", form)).await
    }

    /// The plan, unless a member is invalid or not allowed.
    async fn authorised_plan(&self, mode: &str, text: &str) -> Option<DelegationPlan> {
        let plan = parse_delegation_plan(text, self.agent_bus_members.is_some()).ok()?;
        let targets = plan.targets.as_deref()?;
        if self.agent_bus_members.is_some_and(|members| members != targets) {
            return None;
        }
        let config = load_bus_config(&self.context.state_dir).await;
        let allowed = |id: &String| {
            if *id == self.context.instance_name { self.agent_bus_members.is_some() } else { config.as_ref().is_some_and(|config| is_peer_allowed(config, id)) }
        };
        (targets.iter().all(allowed) && (mode != "verify" || targets.len() == 1)).then_some(plan)
    }

    fn delegation(&self, target: &str, prompt: impl Into<String>, member_index: usize) -> BusDelegateInput {
        let agent_bus_member_index = self.agent_bus_members.map(|_| member_index);
        BusDelegateInput { agent_bus_member_index, ..self.context.delegation(target, prompt) }
    }

    fn is_self(&self, target: &str) -> bool {
        target == self.context.instance_name && self.agent_bus_members.is_none()
    }

    async fn btw(&self, prompt: String) -> Res {
        let (context, locale) = (self.context, self.locale);
        let ran = async {
            if maybe_reply_with_budget_exhausted(context).await? {
                return Ok(());
            }
            let aside = match &context.ask_aside {
                Some(ask) => ask(prompt.clone()).await?,
                None => None,
            };
            let mut turn = context.bus_turn(prompt);
            turn.chat_id = -(2_000_000_000 + (hash::random() * 1_000_000_000.0) as i64);
            turn.workspace_override = None;
            // /btw is a one-off side question: run it on a fresh ephemeral session
            // (sessionIdOverride bypasses getOrCreateSession + bindSession) so it never
            // resumes a stale prior side-question session and never grows stored sessions.
            //
            // Must carry the `tarobot-` marker: every adapter's
            // isLogicalTelegramSessionId() treats anything else as an EXISTING
            // session to resume, so a bare `btw-<uuid>` made Claude run
            // `-r btw-…` → "not a UUID" and the side question failed outright.
            turn.session_id_override = Some(format!("{SIDE_QUESTION_SESSION_PREFIX}{}", hash::uuid()));
            let result = match aside {
                Some(answer) => answer,
                None => context.run(turn).await?.response,
            };
            record_turn_usage_and_budget_audit(context, result.usage.as_ref()).await?;
            let response_text = render_non_empty_engine_text(&result.text, locale);
            let response_chars = len16(&response_text);
            context.say(response_text).await?;
            context.handled("success", context.metadata("btw", obj! { "responseChars": response_chars, "chunkCount": 1 })).await;
            Ok(())
        };
        if let Err(error) = ran.await {
            // An engine of this Bot answers, so its failure reads as after an ordinary message.
            let text = if tb_engine_api::is_aborted(context.abort_signal.as_ref()) {
                host_t!(locale, "已停止。")
            } else {
                let failure = render_core_user_facing_error(&error, ErrorPhase::Engine, locale);
                host_t!(locale, "旁问失败：{0}", re!(r"^(?:错误：|Error: |エラー：)").replace(&failure, ""))
            };
            context.say(text).await?;
            context.failed(bus_failure_detail(&error), context.metadata("btw", obj! {})).await;
        }
        Ok(())
    }

    async fn ask(&self, target: &str, prompt: String) -> Res {
        let (context, locale) = (self.context, self.locale);
        if self.is_self(target) {
            return context.say(host_t!(locale, "不能委托给自己。")).await;
        }
        context.say(host_t!(locale, "正在转发给 {0}...", target)).await?;

        let ran = async {
            let result = context.delegate(self.delegation(target, prompt, 0)).await?;
            let response = host_t!(locale, "[来自 {0}]\n\n{1}", target, render_non_empty_engine_text(&result.text, locale));
            let response_chars = len16(&response);
            context.say(response).await?;
            context.handled("success", context.metadata("ask", obj! { "delegatedTo": target, "responseChars": response_chars })).await;
            Ok(())
        };
        if let Err(error) = ran.await {
            let message = if context.stopped() {
                host_t!(locale, "协作已停止。")
            } else {
                host_t!(locale, "委托给 {0} 失败：{1}", target, describe_bus_failure(&error, locale))
            };
            context.say(message).await?;
            context.failed(bus_failure_detail(&error), context.metadata("ask", obj! { "delegatedTo": target })).await;
        }
        Ok(())
    }

    /// Capture cancellation when a branch settles, so a later Stop does not
    /// relabel an already observed failure. Never infer it from text.
    fn settled(&self, name: &str, result: Res<String>) -> FanResult {
        let stopped = result.is_err() && self.context.stopped();
        FanResult { name: name.to_owned(), result: result.map_err(|error| describe_bus_failure(&error, self.locale)), stopped }
    }

    async fn fan(&self, prompt: String, targets: Option<Vec<String>>) -> Res {
        let (context, locale) = (self.context, self.locale);
        let configured = match targets {
            Some(targets) => targets,
            None => load_bus_config(&context.state_dir).await.map(|config| config.parallel).unwrap_or_default(),
        };
        // Error only when bus.parallel is genuinely empty. A config that lists only
        // the current instance (targets now empty after self-exclusion) still runs a
        // valid local-only fan — don't turn that into an error.
        if configured.is_empty() {
            return context.say(host_t!(locale, "未配置 parallel bot。在 config.json 的 bus.parallel 中添加实例名。")).await;
        }
        // The current instance always runs the prompt locally, so drop it from the
        // peer fan-out — otherwise a self-listed bus.parallel entry would run this
        // instance's turn twice. Mirrors the self-checks in /chain and /ask.
        let targets: Vec<String> = configured.into_iter().filter(|target| !self.is_self(target)).collect();

        if maybe_reply_with_budget_exhausted(context).await? {
            return Ok(());
        }
        context.say(host_t!(locale, "正在并行查询 {0} 个 bot...", targets.len() + 1)).await?;

        let own = async {
            let ran = async {
                let turn = context.turn(prompt.clone());
                let result = context.run(turn).await?.response;
                record_turn_usage_and_budget_audit(context, result.usage.as_ref()).await?;
                Ok(result.text)
            };
            self.settled(&context.instance_name, ran.await)
        };
        let mut branches: Vec<LocalFuture<FanResult>> = vec![Box::pin(own)];
        for (index, target) in targets.iter().enumerate() {
            let delegation = self.delegation(target, prompt.clone(), index);
            branches.push(Box::pin(async move { self.settled(target, context.delegate(delegation).await.map(|answer| answer.text)) }));
        }
        let results = join_all(branches).await;

        let sections: Vec<String> = results
            .iter()
            .map(|branch| match &branch.result {
                _ if branch.stopped => format!("[{}] {}", branch.name, host_t!(locale, "已停止，未返回完成结果。")),
                Err(error) => format!("[{}] Error: {error}", branch.name),
                Ok(text) => format!("[{}]\n{}", branch.name, render_non_empty_engine_text(text, locale)),
            })
            .collect();
        let error_count = results.iter().filter(|branch| branch.result.is_err()).count();
        let stopped = context.stopped();
        let mut outcome = if error_count > 0 || stopped { "error" } else { "success" };

        let (total, completed) = (results.len(), results.len() - error_count);
        let summary = match completed {
            0 if stopped => host_t!(locale, "协作已停止，尚未取得完成结果。"),
            _ if stopped && completed == total => host_t!(locale, "已收到停止请求；所有 {0} 个 Bot 均已返回结果。", completed),
            _ if stopped => host_t!(locale, "协作已停止，已保留 {0}/{1} 个 Bot 返回的结果。", completed, total),
            _ if error_count > 0 => host_t!(locale, "部分完成：{0}/{1} 个 Bot 返回结果。", completed, total),
            _ => String::new(),
        };
        let mut response = sections.join("\n\n---\n\n");
        if !summary.is_empty() {
            response = format!("{summary}\n\n{response}");
        }
        let response_chars = len16(&response);
        if let Err(error) = context.say(response).await {
            outcome = "error";
            context.say(host_t!(locale, "并行执行失败：{0}", describe_bus_failure(&error, locale))).await?;
        }

        let metadata = obj! {
            "fanTargets": targets,
            "errorCount": error_count,
            "responseChars": response_chars,
            "chunkCount": 1,
        };
        context.handled(outcome, context.metadata("fan", metadata)).await;
        Ok(())
    }

    async fn chain(&self, prompt: String, targets: Option<Vec<String>>) -> Res {
        let (context, locale) = (self.context, self.locale);
        let targets = match targets {
            Some(targets) => targets,
            None => load_bus_config(&context.state_dir).await.map(|config| config.chain).unwrap_or_default(),
        };
        if targets.is_empty() {
            return context.say(host_t!(locale, "未配置 chain bot。在 config.json 的 bus.chain 中添加实例名。")).await;
        }
        if targets.iter().any(|target| self.is_self(target)) {
            return context.say(host_t!(locale, "chain 配置不能包含当前实例。请从 bus.chain 中移除 self-target。")).await;
        }
        context.say(host_t!(locale, "正在顺序串联 {0} 个 bot...", targets.len())).await?;

        let mut sections = Vec::new();
        let mut response_chars = 0;
        let ran: Res = async {
            let mut stage_prompt = prompt.clone();
            for (index, target) in targets.iter().enumerate() {
                context.throw_if_aborted()?;
                context.say(host_t!(locale, "正在执行第 {0}/{1} 步：{2}", index + 1, targets.len(), target)).await?;
                let result = context.delegate(self.delegation(target, stage_prompt, index)).await?;
                let stage_text = render_non_empty_engine_text(&result.text, locale);
                sections.push(host_t!(locale, "[链路阶段 {0}: {1}]\n{2}", index + 1, target, &stage_text));
                context.throw_if_aborted()?;
                stage_prompt = build_chain_stage_prompt(locale, &prompt, target, &stage_text);
            }
            let response = sections.join("\n\n---\n\n");
            response_chars = len16(&response);
            context.say(response).await
        }
        .await;
        let mut outcome = "success";
        if let Err(error) = ran {
            outcome = "error";
            let status = if context.stopped() {
                host_t!(locale, "串联已停止。")
            } else {
                host_t!(locale, "串联执行失败：{0}", describe_bus_failure(&error, locale))
            };
            let text = std::iter::once(&status).chain(&sections).map(String::as_str).collect::<Vec<_>>().join("\n\n");
            context.say(text).await?;
        }

        let metadata = obj! {
            "chainTargets": targets,
            "stageCount": sections.len(),
            "responseChars" ?: counted(response_chars),
            "chunkCount" ?: counted(response_chars).map(|_| 1),
        };
        context.handled(outcome, context.metadata("chain", metadata)).await;
        Ok(())
    }

    async fn verify(&self, prompt: String, targets: Option<Vec<String>>) -> Res {
        let (context, locale) = (self.context, self.locale);
        let verifier = match targets {
            Some(targets) => targets.into_iter().next(),
            None => load_bus_config(&context.state_dir).await.and_then(|config| config.verifier),
        };
        let Some(verifier) = verifier.filter(|verifier| !verifier.is_empty()) else {
            return context.say(host_t!(locale, "未配置验证 bot。在 config.json 的 bus.verifier 中设置实例名。")).await;
        };
        if self.is_self(&verifier) {
            return context.say(host_t!(locale, "验证 bot 不能是自己。")).await;
        }
        if maybe_reply_with_budget_exhausted(context).await? {
            return Ok(());
        }
        context.say(host_t!(locale, "正在执行...")).await?;

        let mut response_chars = 0;
        let mut initial_answer = String::new();
        let ran: Res = async {
            let result = context.run(context.turn(prompt.clone())).await?.response;
            record_turn_usage_and_budget_audit(context, result.usage.as_ref()).await?;
            initial_answer = render_non_empty_engine_text(&result.text, locale);
            context.throw_if_aborted()?;

            context.say(host_t!(locale, "正在让 {0} 验证...", &verifier)).await?;
            let question = host_t!(locale, "请验证以下回复的正确性和质量：\n\n原始问题：{0}\n\n回复：{1}", &prompt, &initial_answer);
            let verified = context.delegate(self.delegation(&verifier, question, 0)).await?;
            let response = [
                &*host_t!(locale, "[{0} 的回复]", &context.instance_name),
                &initial_answer,
                "",
                "---",
                "",
                &host_t!(locale, "[{0} 的验证]", &verifier),
                &render_non_empty_engine_text(&verified.text, locale),
            ]
            .join("\n");
            response_chars = len16(&response);
            context.say(response).await
        }
        .await;
        let mut outcome = "success";
        if let Err(error) = ran {
            outcome = "error";
            let mut text = if context.stopped() {
                host_t!(locale, "复核已停止。")
            } else {
                host_t!(locale, "验证流程失败：{0}", describe_bus_failure(&error, locale))
            };
            if !initial_answer.is_empty() {
                text = format!("{text}\n\n{}", host_t!(locale, "以下为尚未完成复核的原始回答：\n\n{0}", &initial_answer));
            }
            context.say(text).await?;
        }

        let metadata = obj! {
            "verifier": verifier,
            "responseChars" ?: counted(response_chars),
            "chunkCount" ?: counted(response_chars).map(|_| 1),
        };
        context.handled(outcome, context.metadata("verify", metadata)).await;
        Ok(())
    }
}
