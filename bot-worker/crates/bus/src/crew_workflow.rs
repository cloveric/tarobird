//! `src/core/shared/crew-workflow.ts`: the research crew. A coordinator splits
//! the task into questions; a researcher, an analyst, a writer and a reviewer
//! work one after the other.
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use futures_util::future::join_all;
use tb_board::crew_run_store::{CrewRunRecord, CrewRunStore};
use tb_engine_api::{AdapterUsage, Locale};
use tb_js::promise::LocalFuture;
use tb_js::string::{len16, trim};
use tb_js::{JsError, Map, Res, Value, hash, obj, re, time};
use tb_locale::host_t;
use tb_state::timeline_log::{TimelineEvent, TimelineEventType};

use crate::bus_config::{BusCrewConfig, is_peer_allowed, load_bus_config};
use crate::bus_protocol::BUS_PROTOCOL_ERROR;
use crate::error_presentation::{bus_failure_detail, describe_bus_failure};
use crate::turn_bookkeeping::{
    CommandContext, Handled, append_update_handle_audit_event_best_effort, maybe_reply_with_budget_exhausted, record_turn_usage_and_budget_audit,
};
use tb_runtime::timeline_events::append_timeline_event_best_effort;

const WORKFLOW: &str = "research-report";
/// The names of the roles, in the order of an Agent Bus run's members.
const ROLES: [&str; 4] = ["researcher", "analyst", "writer", "reviewer"];

pub struct CrewRoleInput {
    pub role: &'static str,
    pub target_name: String,
    pub prompt: String,
    pub timeout_ms: u64,
}

#[derive(Clone, Debug, Default)]
pub struct CrewRoleReply {
    pub text: String,
    pub usage: Option<AdapterUsage>,
}

pub type CrewRoleDelegate = Rc<dyn Fn(CrewRoleInput) -> LocalFuture<'static, Res<CrewRoleReply>>>;

/// What the callers of `handleCrewCoreWorkflow` choose; the default is the
/// Bot's saved crew.
#[derive(Default)]
pub struct CrewWorkflow {
    pub agent_bus: bool,
    pub crew_config: Option<BusCrewConfig>,
    pub coordinator_name: Option<String>,
    pub active_run_key: Option<String>,
    /// `None` hands the roles to other Bots.
    pub delegate_role: Option<CrewRoleDelegate>,
    pub audit_command: Option<&'static str>,
    pub audit_metadata: Value,
}

thread_local! {
    static ACTIVE_CREW_RUN_KEYS: RefCell<HashSet<String>> = RefCell::default();
}

struct ActiveCrewRun(String);

impl ActiveCrewRun {
    /// `None` while the same conversation runs another crew.
    fn claim(key: String) -> Option<Self> {
        ACTIVE_CREW_RUN_KEYS.with_borrow_mut(|keys| keys.insert(key.clone())).then_some(Self(key))
    }
}

impl Drop for ActiveCrewRun {
    fn drop(&mut self) {
        ACTIVE_CREW_RUN_KEYS.with_borrow_mut(|keys| keys.remove(&self.0));
    }
}

const SYNTHETIC_COORDINATOR_CHAT_ID_BASE: i64 = 9_007_199_254_740_991 - 1_000_000_000;
const CREW_RESEARCH_TIMEOUT_MS: u64 = 60_000;
const CREW_ANALYSIS_TIMEOUT_MS: u64 = 120_000;
const CREW_WRITING_TIMEOUT_MS: u64 = 120_000;
const CREW_REVIEW_TIMEOUT_MS: u64 = 120_000;
// Every sub-question targets the same researcher, whose Bus listener admits at
// most eight requests at once; stay well below it and leave room for others.
const CREW_RESEARCH_CONCURRENCY: usize = 4;

fn create_synthetic_coordinator_chat_id() -> i64 {
    -(SYNTHETIC_COORDINATOR_CHAT_ID_BASE + (hash::random() * 1_000_000_000.0) as i64)
}

fn parse_coordinator_subquestions(text: &str, max_questions: i64) -> Vec<String> {
    let lines = re!(r"\r?\n").split(text).into_iter().map(trim).filter(|line| !line.is_empty()).map(|line| {
        let line = re!(r"^[-*•]\s+").replace(line, "");
        let line = re!(r"^\d+[.)]\s+").replace(&line, "");
        trim(&line).to_owned()
    });
    lines.filter(|line| !line.is_empty()).take(usize::try_from(max_questions).unwrap_or(0)).collect()
}

fn build_decomposition_prompt(locale: Locale, user_prompt: &str, max_questions: i64) -> String {
    let target_range = if max_questions >= 3 { host_t!(locale, "3 到 {0}", max_questions) } else { host_t!(locale, "最多 {0} 个", max_questions) };
    host_t!(
        locale,
        "你是 coordinator agent。你的唯一工作是把用户研究任务拆成 {0}研究子问题。\n只返回子问题列表，每行一个。\n不要回答问题本身，不要解释，不要写前言。\n最多返回 {1} 个子问题。\n\n用户任务：\n{2}",
        target_range,
        max_questions,
        user_prompt
    )
}

fn build_research_prompt(locale: Locale, original_prompt: &str, sub_question: &str) -> String {
    host_t!(
        locale,
        "你是研究 specialist。你的唯一工作是查找并整理准确、尽量新的信息。\n输出要求：\n- 每条信息尽量标注来源\n- 给每条信息标注置信度（high/medium/low）\n- 如果可能过时，要明确标出\n- 不要分析，不要写总结性 prose\n\n原始任务：{0}\n研究子问题：{1}",
        original_prompt,
        sub_question
    )
}

/// A question with what was found, or why nothing was.
struct Research {
    question: String,
    result: Result<String, String>,
}

fn build_research_packet(entries: &[Research]) -> String {
    let sections: Vec<String> = entries
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let heading = format!("SUB-QUESTION {}: {}", index + 1, entry.question);
            match &entry.result {
                Ok(finding) => format!("{heading}\n{finding}"),
                Err(error) => format!("{heading}\nRESEARCH FAILED: {error}"),
            }
        })
        .collect();
    sections.join("\n\n---\n\n")
}

fn build_analyst_prompt(locale: Locale, original_prompt: &str, research_packet: &str) -> String {
    host_t!(
        locale,
        "你是 analyst specialist。你的唯一工作是分析研究结果并提炼洞察。\n给定原始研究数据：\n- 识别 3 到 5 个最重要的模式\n- 标出来源之间的矛盾\n- 标出证据不足的断言\n- 只输出结构化分析，不要写最终报告\n\n原始任务：{0}\n\n研究数据：\n{1}",
        original_prompt,
        research_packet
    )
}

fn build_writer_prompt(locale: Locale, original_prompt: &str, research_packet: &str, analysis: &str) -> String {
    host_t!(
        locale,
        "你是 writer specialist。你的唯一工作是把分析结果写成清晰、专业、可读的报告。\n要求：\n- 先给 executive summary\n- 然后给结构化章节\n- 尽量引用具体数字和来源\n- 可扫描，3 分钟内能抓住重点\n- 不要做新的研究，不要擅自改变分析结论\n\n原始任务：{0}\n\n研究数据：\n{1}\n\n分析结果：\n{2}",
        original_prompt,
        research_packet,
        analysis
    )
}

fn build_reviewer_prompt(locale: Locale, original_prompt: &str, research_packet: &str, draft: &str) -> String {
    host_t!(
        locale,
        "你是 reviewer specialist。你的唯一工作是把完成稿和原始研究对照检查。\n检查：\n- 有无未被研究支持的断言\n- 有无遗漏的重要发现\n- 是否存在逻辑不一致或弱推理\n- 数字和统计是否准确\n- 可读性是否有明显问题\n\n严格按以下格式返回：\nVERDICT: PASS 或 REVISE\nISSUES:\n- issue 1\n- issue 2\n\n原始任务：{0}\n\n原始研究：\n{1}\n\n草稿：\n{2}",
        original_prompt,
        research_packet,
        draft
    )
}

fn build_writer_revision_prompt(locale: Locale, original_prompt: &str, research_packet: &str, analysis: &str, draft: &str, review_issues: &str) -> String {
    host_t!(
        locale,
        "你是 writer specialist。请基于 reviewer 的问题修订当前报告。\n不要重新研究；只根据已有研究和分析修订。\n\n原始任务：{0}\n\n原始研究：\n{1}\n\n分析结果：\n{2}\n\n当前草稿：\n{3}\n\nReviewer 提出的问题：\n{4}",
        original_prompt,
        research_packet,
        analysis,
        draft,
        review_issues
    )
}

struct Verdict {
    /// `pass` or `revise`
    verdict: &'static str,
    issues: String,
}

fn parse_reviewer_verdict(text: &str) -> Verdict {
    let passed = re!(r"VERDICT:\s*(PASS|REVISE)", "i").exec(text).is_some_and(|found| found.at(1).to_uppercase() == "PASS");
    let issues = re!(r"ISSUES:\s*([\s\S]*)", "i").exec(text).map_or_else(|| trim(text), |found| trim(found.at(1))).to_owned();
    Verdict { verdict: if passed { "pass" } else { "revise" }, issues }
}

/// Runs `map` over the items, at most `limit` at a time. The results are those
/// of the items that ran, in the order of the items.
async fn map_with_concurrency<'a, T, R, F: Future<Output = Res<R>>>(
    items: &'a [T],
    limit: usize,
    map: impl Fn(&'a T) -> F,
    stopped: impl Fn() -> bool,
) -> (Vec<R>, Option<JsError>) {
    let results: Vec<RefCell<Option<R>>> = items.iter().map(|_| RefCell::new(None)).collect();
    let (next, failure) = (Cell::new(0), RefCell::new(None));
    let worker = || async {
        while next.get() < items.len() && !stopped() && failure.borrow().is_none() {
            let index = next.replace(next.get() + 1);
            match map(&items[index]).await {
                Ok(result) => *results[index].borrow_mut() = Some(result),
                Err(error) => {
                    failure.borrow_mut().get_or_insert(error);
                }
            }
        }
    };
    // Stop admitting queued questions on cancellation, but drain every admitted
    // worker before returning its results or propagating the first failure.
    join_all((0..limit.min(items.len())).map(|_| worker())).await;
    (results.into_iter().filter_map(RefCell::into_inner).collect(), failure.into_inner())
}

/// One running crew.
struct Crew<'a> {
    context: &'a CommandContext,
    locale: Locale,
    config: &'a BusCrewConfig,
    options: &'a CrewWorkflow,
    /// The name this Bot has in the crew.
    current_instance: &'a str,
    run_id: String,
    store: CrewRunStore,
    coordinator_chat_id: i64,
    active_stage: Cell<&'static str>,
}

/// `false`: this Bot coordinates no crew.
pub async fn handle_crew_core_workflow(context: &CommandContext, options: CrewWorkflow) -> Res<bool> {
    let locale = context.locale;
    let saved = match options.crew_config {
        Some(_) => None,
        None => load_bus_config(&context.state_dir).await.and_then(|config| config.crew),
    };
    let current_instance = options.coordinator_name.as_deref().unwrap_or(&context.instance_name);
    let Some(config) = options.crew_config.as_ref().or(saved.as_ref()).filter(|crew| crew.coordinator == current_instance) else {
        return Ok(false);
    };

    // An Agent Bus run names its roles explicitly. As for fan/chain/verify,
    // reject an unauthorized remote role before any coordinator turn. Roles on
    // the coordinator run locally; each delegation still checks both sides.
    if options.agent_bus && options.delegate_role.is_none() {
        let bus = load_bus_config(&context.state_dir).await;
        let roles = &config.roles;
        let refused = |id: &&String| **id != current_instance && !bus.as_ref().is_some_and(|bus| is_peer_allowed(bus, id));
        if [&roles.researcher, &roles.analyst, &roles.writer, &roles.reviewer].iter().any(refused) {
            context.say(host_t!(locale, "协作成员无效或尚未获准。请重新选择成员并检查协作权限；任务未启动。")).await?;
            return Ok(true);
        }
    }

    let active_run_key = options.active_run_key.clone().unwrap_or_else(|| format!("{}:{}", context.state_dir, context.message.conversation_key));
    let Some(_active) = ActiveCrewRun::claim(active_run_key) else {
        context.say(host_t!(locale, "当前聊天已有 crew 正在运行。")).await?;
        return Ok(true);
    };
    if maybe_reply_with_budget_exhausted(context).await? {
        return Ok(true);
    }

    let crew = Crew {
        context,
        locale,
        config,
        options: &options,
        current_instance,
        run_id: hash::uuid(),
        store: CrewRunStore::new(&context.state_dir),
        coordinator_chat_id: create_synthetic_coordinator_chat_id(),
        active_stage: Cell::new("decomposition"),
    };
    crew.create().await?;
    crew.timeline(TimelineEventType::CrewRunStarted, None, "success", None, obj! {}).await;
    context.say(host_t!(locale, "正在运行 research-report crew...")).await?;
    if let Err(error) = crew.run().await {
        crew.failed(&error).await?;
    }
    Ok(true)
}

impl Crew<'_> {
    async fn create(&self) -> Res {
        let created_at = time::now_iso();
        let message = &self.context.message;
        let record = obj! {
            "runId": self.run_id.as_str(),
            "workflow": WORKFLOW,
            "status": "running",
            "currentStage": "decomposition",
            "coordinator": self.current_instance,
            "chatId": message.chat_id,
            "userId": message.user_id,
            "locale": self.locale.as_str(),
            "originalPrompt": message.text.as_str(),
            "createdAt": created_at.as_str(),
            "updatedAt": created_at.as_str(),
            "stages": obj! {},
        };
        let Value::Object(record) = record else { return Ok(()) };
        self.store.create(&CrewRunRecord(record)).await
    }

    async fn update(&self, mutate: impl FnOnce(&mut CrewRunRecord) -> Res) -> Res {
        self.store.update(&self.run_id, mutate).await.map(|_| ())
    }

    /// Records the stage as begun. Nothing begins once the crew is stopped.
    async fn start_stage(&self, stage: &'static str, fields: Value) -> Res {
        self.update(|record| {
            self.context.throw_if_aborted()?;
            record.set("currentStage", stage);
            record.merge_stage(stage, &stage_fields("running", fields));
            Ok(())
        })
        .await
    }

    /// Replaces the record of the stage by its result.
    async fn complete_stage(&self, stage: &'static str, fields: Value) -> Res {
        self.update(|record| {
            record.set_stage(stage, stage_fields("completed", fields).into());
            Ok(())
        })
        .await
    }

    async fn stage_started(&self, stage: &'static str, metadata: Value) {
        self.timeline(TimelineEventType::CrewStageStarted, Some(stage), "success", None, metadata).await;
    }

    async fn stage_completed(&self, stage: &'static str, outcome: &str, metadata: Value) {
        self.timeline(TimelineEventType::CrewStageCompleted, Some(stage), outcome, None, metadata).await;
    }

    /// `appendCrewTimelineEvent`
    async fn timeline(&self, kind: TimelineEventType, stage: Option<&str>, outcome: &str, detail: Option<String>, rest: Value) {
        let metadata = obj! { "runId": self.run_id.as_str(), "workflow": WORKFLOW, "stage" ?: stage };
        let event = TimelineEvent {
            message_thread_id: None,
            conversation_key: None,
            outcome: Some(outcome.to_owned()),
            detail,
            metadata: Some(spread(metadata, rest)),
            ..self.context.timeline_event(kind)
        };
        append_timeline_event_best_effort(&self.context.state_dir, event, "crew timeline event").await;
    }

    async fn announce(&self, text: String) -> Res {
        self.context.throw_if_aborted()?;
        self.context.say(text).await
    }

    async fn run_coordinator_turn(&self, text: String) -> Res<String> {
        self.context.throw_if_aborted()?;
        let mut turn = self.context.bus_turn(text);
        turn.chat_id = self.coordinator_chat_id;
        turn.session_id_override = Some(format!("tarobot-crew-{}", self.run_id));
        let result = self.context.run(turn).await?.response;
        record_turn_usage_and_budget_audit(self.context, result.usage.as_ref()).await?;
        Ok(result.text)
    }

    /// `delegateRole` with `recordDelegatedUsage` behind it.
    async fn delegate_role(&self, role: &'static str, target_name: &str, prompt: String, timeout_ms: u64) -> Res<String> {
        let context = self.context;
        context.throw_if_aborted()?;
        let reply = match &self.options.delegate_role {
            Some(delegate) => delegate(CrewRoleInput { role, target_name: target_name.to_owned(), prompt, timeout_ms }).await?,
            None => {
                let mut input = context.delegation(target_name, prompt);
                input.from_instance = self.current_instance.to_owned();
                input.timeout_ms = Some(timeout_ms);
                input.agent_bus_member_index = ROLES.iter().position(|known| *known == role).filter(|_| self.options.agent_bus);
                CrewRoleReply { text: context.delegate(input).await?.text, usage: None }
            }
        };
        if reply.usage.is_some() {
            record_turn_usage_and_budget_audit(context, reply.usage.as_ref()).await?;
        }
        Ok(reply.text)
    }

    /// Splits the task into questions.
    async fn decompose(&self) -> Res<Vec<String>> {
        let locale = self.locale;
        self.start_stage("decomposition", obj! {}).await?;
        self.stage_started("decomposition", obj! {}).await;
        self.announce(host_t!(locale, "Coordinator 正在拆分研究问题...")).await?;
        let max_questions = self.config.max_research_questions;
        let decomposition = self.run_coordinator_turn(build_decomposition_prompt(locale, &self.context.message.text, max_questions)).await?;
        let sub_questions = parse_coordinator_subquestions(&decomposition, max_questions);
        if sub_questions.is_empty() {
            return Err(JsError::new(host_t!(locale, "Coordinator 没有生成可用的研究子问题。")));
        }
        self.complete_stage("decomposition", obj! { "output": decomposition, "subQuestions": sub_questions }).await?;
        self.stage_completed("decomposition", "success", obj! { "questionCount": sub_questions.len() }).await;
        Ok(sub_questions)
    }

    async fn research_question(&self, question: &str) -> Res<Research> {
        let prompt = build_research_prompt(self.locale, &self.context.message.text, question);
        let result = match self.delegate_role("researcher", &self.config.roles.researcher, prompt, CREW_RESEARCH_TIMEOUT_MS).await {
            Err(error) if self.stopped_by(&error) => return Err(error),
            result => result.map_err(|error| error.message().to_owned()),
        };
        Ok(Research { question: question.to_owned(), result })
    }

    /// The findings as one text for the later stages.
    async fn research(&self, sub_questions: &[String]) -> Res<String> {
        let (context, locale) = (self.context, self.locale);
        let question_count = sub_questions.len();
        self.start_stage("research", obj! { "subQuestions": sub_questions }).await?;
        self.active_stage.set("research");
        self.stage_started("research", obj! { "questionCount": question_count }).await;
        self.announce(host_t!(locale, "研究阶段：{0} 个子问题", question_count)).await?;
        let (results, failure) =
            map_with_concurrency(sub_questions, CREW_RESEARCH_CONCURRENCY, |question| self.research_question(question), || context.stopped()).await;

        let findings: Vec<&str> = results.iter().filter_map(|entry| entry.result.as_deref().ok()).collect();
        let failed: Vec<Value> =
            results.iter().filter_map(|entry| Some(obj! { "question": entry.question.as_str(), "error": entry.result.as_ref().err()?.as_str() })).collect();
        let research_packet = build_research_packet(&results);
        self.update(|record| {
            let fields = obj! {
                "subQuestions": sub_questions,
                "findings": findings,
                "researchPacket": research_packet.as_str(),
                "failedQuestions": failed,
            };
            record.merge_stage("research", &stage_fields("running", fields));
            Ok(())
        })
        .await?;
        // Preserve completed findings before the outer cancellation handler closes
        // research. Cancelled questions are not ordinary research failures, and a
        // partially successful stopped batch must never advance to analysis.
        context.throw_if_aborted()?;
        if let Some(error) = failure {
            return Err(error);
        }
        if findings.is_empty() {
            return Err(JsError::new(host_t!(locale, "所有 research specialist 子任务都失败了。")));
        }
        self.update(|record| {
            context.throw_if_aborted()?;
            record.merge_stage("research", &stage_fields("completed", obj! {}));
            Ok(())
        })
        .await?;
        context.throw_if_aborted()?;
        if !failed.is_empty() {
            let text = match failed.len() {
                1 => host_t!(locale, "研究阶段完成，但有 1 个子问题失败。"),
                count => host_t!(locale, "研究阶段完成，但有 {0} 个子问题失败。", count),
            };
            self.announce(text).await?;
        }
        let outcome = if failed.is_empty() { "success" } else { "partial" };
        self.stage_completed("research", outcome, obj! { "questionCount": question_count, "failedQuestionCount": failed.len() }).await;
        Ok(research_packet)
    }

    async fn analyse(&self, research_packet: &str) -> Res<String> {
        let locale = self.locale;
        self.context.throw_if_aborted()?;
        self.start_stage("analysis", obj! {}).await?;
        self.active_stage.set("analysis");
        self.stage_started("analysis", obj! {}).await;
        self.announce(host_t!(locale, "分析阶段...")).await?;
        let prompt = build_analyst_prompt(locale, &self.context.message.text, research_packet);
        let analysis = self.delegate_role("analyst", &self.config.roles.analyst, prompt, CREW_ANALYSIS_TIMEOUT_MS).await?;
        self.complete_stage("analysis", obj! { "output": analysis }).await?;
        self.stage_completed("analysis", "success", obj! {}).await;
        Ok(analysis)
    }

    /// Writes the report, or revises `draft` for the reviewer's issues.
    async fn write(&self, research_packet: &str, analysis: &str, revision: Option<(usize, &str, &str)>) -> Res<String> {
        let (locale, task) = (self.locale, &self.context.message.text);
        let count = revision.map_or(0, |(count, ..)| count);
        let draft = revision.map(|(_, draft, _)| draft);
        self.start_stage("writing", obj! { "draft" ?: draft, "revisionCount": count }).await?;
        self.active_stage.set("writing");
        self.stage_started("writing", obj! { "revisionCount": count, "revisionReason" ?: revision.map(|(.., issues)| issues) }).await;
        let (notice, prompt) = match revision {
            None => (host_t!(locale, "写作阶段..."), build_writer_prompt(locale, task, research_packet, analysis)),
            Some((_, draft, issues)) => {
                (host_t!(locale, "Reviewer 提出了问题，正在回写修订..."), build_writer_revision_prompt(locale, task, research_packet, analysis, draft, issues))
            }
        };
        self.announce(notice).await?;
        let draft = self.delegate_role("writer", &self.config.roles.writer, prompt, CREW_WRITING_TIMEOUT_MS).await?;
        self.complete_stage("writing", obj! { "draft": draft.as_str(), "revisionCount": count }).await?;
        self.stage_completed("writing", "success", obj! { "revisionCount": count }).await;
        Ok(draft)
    }

    /// `revision_count` is given for a revised draft, which is not announced.
    async fn review(&self, research_packet: &str, draft: &str, revision_count: Option<usize>) -> Res<Verdict> {
        let locale = self.locale;
        self.start_stage("review", obj! {}).await?;
        self.active_stage.set("review");
        self.stage_started("review", obj! { "revisionCount" ?: revision_count }).await;
        if revision_count.is_none() {
            self.announce(host_t!(locale, "审查阶段...")).await?;
        }
        let prompt = build_reviewer_prompt(locale, &self.context.message.text, research_packet, draft);
        let text = self.delegate_role("reviewer", &self.config.roles.reviewer, prompt, CREW_REVIEW_TIMEOUT_MS).await?;
        let review = parse_reviewer_verdict(&text);
        self.complete_stage("review", obj! { "output": text, "verdict": review.verdict, "issues": review.issues.as_str() }).await?;
        let outcome = if review.verdict == "pass" { "success" } else { "review" };
        self.stage_completed("review", outcome, obj! { "verdict": review.verdict, "revisionCount" ?: revision_count }).await;
        Ok(review)
    }

    async fn run(&self) -> Res {
        let context = self.context;
        let sub_questions = self.decompose().await?;
        let research_packet = self.research(&sub_questions).await?;
        let analysis = self.analyse(&research_packet).await?;
        let mut draft = self.write(&research_packet, &analysis, None).await?;
        let mut review = self.review(&research_packet, &draft, None).await?;
        let mut revision_count = 0;
        while review.verdict == "revise" && (revision_count as i64) < self.config.max_revision_rounds {
            revision_count += 1;
            draft = self.write(&research_packet, &analysis, Some((revision_count, &draft, &review.issues))).await?;
            review = self.review(&research_packet, &draft, Some(revision_count)).await?;
        }

        let response_chars = len16(&draft);
        self.announce(draft.clone()).await?;
        self.update(|record| {
            context.throw_if_aborted()?;
            record.set("status", "completed");
            record.set("currentStage", "completed");
            record.set("finalOutput", draft);
            Ok(())
        })
        .await?;
        self.timeline(TimelineEventType::CrewRunCompleted, None, "success", None, obj! { "reviewerVerdict": review.verdict }).await;

        let roles = &self.config.roles;
        let metadata = obj! {
            "researcher": roles.researcher.as_str(),
            "analyst": roles.analyst.as_str(),
            "writer": roles.writer.as_str(),
            "reviewer": roles.reviewer.as_str(),
            "researchQuestionCount": sub_questions.len(),
            "reviewerVerdict": review.verdict,
            "responseChars": response_chars,
            "chunkCount": 1,
        };
        context.handled("success", self.audit_metadata(metadata)).await;
        Ok(())
    }

    fn audit_metadata(&self, rest: Value) -> Value {
        let audit = match &self.options.audit_metadata {
            Value::Object(audit) => audit.clone(),
            _ => Map::new(),
        };
        let metadata = obj! { ..audit, "workflow": WORKFLOW, "coordinator": self.current_instance };
        self.context.metadata(self.options.audit_command.unwrap_or("crew"), spread(metadata, rest).into())
    }

    fn stopped_by(&self, error: &JsError) -> bool {
        self.context.stopped() || error.is(BUS_PROTOCOL_ERROR) && error.has_code("cancelled")
    }

    async fn failed(&self, error: &JsError) -> Res {
        let (context, locale) = (self.context, self.locale);
        let stopped = self.stopped_by(error);
        let detail = bus_failure_detail(error);
        let active_stage = self.active_stage.get();
        self.update(|record| {
            record.set("status", if stopped { "cancelled" } else { "failed" });
            record.set("currentStage", active_stage);
            if stopped {
                record.remove("lastError");
            } else {
                record.set("lastError", detail.as_str());
            }
            // Stop between stages ends the run without rewriting a completed result
            // or inventing a stage that was never entered.
            let running = record.stage(active_stage).and_then(|stage| stage.get("status")).and_then(Value::as_str) == Some("running");
            if !stopped || running {
                let status = if stopped { "cancelled" } else { "failed" };
                record.merge_stage(active_stage, &stage_fields(status, obj! { "detail": detail.as_str() }));
            }
            Ok(())
        })
        .await?;
        let (kind, outcome) = if stopped { (TimelineEventType::CrewRunCancelled, "stopped") } else { (TimelineEventType::CrewRunFailed, "error") };
        // The stage stands behind the workflow here, as in every other event.
        self.timeline(kind, Some(active_stage), outcome, Some(detail.clone()), obj! {}).await;
        let text = if stopped {
            host_t!(locale, "研究团队已停止。已完成的结果会保留。")
        } else {
            host_t!(locale, "Crew 执行失败：{0}", describe_bus_failure(error, locale))
        };
        context.say(text).await?;
        append_update_handle_audit_event_best_effort(context, Handled { outcome, detail: Some(detail), metadata: self.audit_metadata(obj! {}) }).await;
        Ok(())
    }
}

/// `{ status, updatedAt, ...rest }`
fn stage_fields(status: &str, rest: Value) -> Map<String, Value> {
    spread(obj! { "status": status, "updatedAt": time::now_iso() }, rest)
}

/// `{ ...first, ...rest }`
fn spread(first: Value, rest: Value) -> Map<String, Value> {
    let mut map = Map::new();
    for part in [first, rest] {
        if let Value::Object(part) = part {
            map.extend(part);
        }
    }
    map
}
