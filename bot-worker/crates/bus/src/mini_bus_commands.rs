//! `src/core/shared/mini-bus-commands.ts`: `/mini`, which lets the
//! conversations of one group hand each other tasks.
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use futures_util::future::join_all;
use tb_board::mini_bus_store::{
    MINI_BUS_CREW_ROLES, MiniBusCrewRole, MiniBusGroupRecord, MiniBusPeerInput, MiniBusPeerRecord, MiniBusStore, normalize_mini_bus_crew_role,
    normalize_mini_bus_peer_name,
};
use tb_engine_api::{AdapterUsage, Locale};
use tb_js::json::number_text;
use tb_js::promise::Chain;
use tb_js::string::{len16, trim};
use tb_js::{JsError, Res, Value, obj, re};
use tb_locale::host_t;

use crate::bus_config::{BusCrewConfig, BusCrewRoles};
use crate::crew_workflow::{CrewRoleDelegate, CrewRoleInput, CrewRoleReply, CrewWorkflow, handle_crew_core_workflow};
use crate::turn_bookkeeping::{
    CommandContext, Handled, append_update_handle_audit_event_best_effort, maybe_reply_with_budget_exhausted, record_turn_usage_and_budget_audit,
};

fn render_non_empty_mini_text(text: &str, locale: Locale) -> String {
    match trim(text) {
        "" => host_t!(locale, "（该 Mini 未返回文本）"),
        text => text.to_owned(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum MiniBusAction {
    Status,
    Here {
        name: String,
    },
    Remove {
        name: String,
    },
    Order {
        names: Vec<String>,
    },
    Parallel {
        names: Vec<String>,
    },
    /// `None` turns the verifier off.
    Verifier {
        name: Option<String>,
    },
    Role {
        role: String,
        name: String,
    },
    Crew {
        prompt: String,
    },
    CrewStatus,
    Ask {
        name: String,
        prompt: String,
    },
    Fan {
        prompt: String,
    },
    Chain {
        prompt: String,
    },
    Verify {
        raw: String,
    },
    Usage,
}

impl MiniBusAction {
    /// `action.kind`
    fn kind(&self) -> &'static str {
        match self {
            Self::Status => "status",
            Self::Here { .. } => "here",
            Self::Remove { .. } => "remove",
            Self::Order { .. } => "order",
            Self::Parallel { .. } => "parallel",
            Self::Verifier { .. } => "verifier",
            Self::Role { .. } => "role",
            Self::Crew { .. } => "crew",
            Self::CrewStatus => "crewStatus",
            Self::Ask { .. } => "ask",
            Self::Fan { .. } => "fan",
            Self::Chain { .. } => "chain",
            Self::Verify { .. } => "verify",
            Self::Usage => "usage",
        }
    }
}

fn parse_mini_bus_command(text: &str) -> Option<MiniBusAction> {
    use MiniBusAction as Action;
    let found = re!(r"^\/mini(?:@\w+)?(?:\s+([\s\S]+))?$", "i").exec(trim(text))?;
    let body = trim(found.get(1).unwrap_or(""));
    if body.is_empty() || body.to_lowercase() == "status" {
        return Some(Action::Status);
    }

    let mut words = re!(r"\s+").split(body).into_iter();
    let action = words.next().unwrap_or("").to_lowercase();
    // The original joins the words with single spaces, also in prompts.
    let words: Vec<&str> = words.collect();
    let rest = words.join(" ");
    let names = || words.iter().map(|word| (*word).to_owned()).collect();
    if words.is_empty() && action != "crew" {
        return Some(Action::Usage);
    }

    Some(match &*action {
        "here" | "add" | "set" => Action::Here { name: rest },
        "rm" | "remove" | "delete" => Action::Remove { name: rest },
        "order" | "chain-order" => Action::Order { names: names() },
        "parallel" | "fan-order" => Action::Parallel { names: names() },
        "verifier" | "reviewer" => Action::Verifier { name: (rest.to_lowercase() != "off").then_some(rest) },
        "role" => match &*words {
            [role, name] => Action::Role { role: (*role).to_owned(), name: (*name).to_owned() },
            _ => Action::Usage,
        },
        "crew" if rest.is_empty() || rest.to_lowercase() == "status" => Action::CrewStatus,
        "crew" => match re!(r"^research-report\s+([\s\S]+)$", "i").exec(&rest) {
            Some(found) => Action::Crew { prompt: trim(found.at(1)).to_owned() },
            None => Action::Usage,
        },
        "ask" => match rest.split_once(' ') {
            Some((name, prompt)) => Action::Ask { name: name.to_owned(), prompt: prompt.to_owned() },
            None => Action::Usage,
        },
        "fan" => Action::Fan { prompt: rest },
        "chain" => Action::Chain { prompt: rest },
        "verify" => Action::Verify { raw: rest },
        _ => Action::Usage,
    })
}

fn render_mini_bus_usage(locale: Locale) -> String {
    host_t!(
        locale,
        "用法: /mini [status|here <名称>|rm <名称>|order <名称...>|parallel <名称...>|verifier <名称|off>|role <角色> <名称>|crew research-report <提示>|ask <名称> <提示>|fan <提示>|chain <提示>|verify [名称] <提示>]"
    )
}

fn render_invalid_peer_name(locale: Locale) -> String {
    host_t!(locale, "名称无效。请使用 1-32 位小写字母、数字、下划线或连字符。")
}

fn render_no_mini_peers(locale: Locale) -> String {
    host_t!(locale, "当前群还没有 Mini Bus topic peer。请在每个目标 topic 内发送 /mini here <名称>。")
}

fn topic(peer: &MiniBusPeerRecord) -> String {
    peer.message_thread_id().map_or_else(|| "main chat".to_owned(), |thread| format!("topic {thread}"))
}

fn render_mini_bus_status(locale: Locale, group: &MiniBusGroupRecord, current_conversation_key: &str) -> String {
    if group.peers.is_empty() {
        return render_no_mini_peers(locale);
    }
    let listed = |names: &[String], separator: &str, default: &str| if names.is_empty() { host_t!(locale, default) } else { names.join(separator) };
    let mut rows = vec![host_t!(locale, "当前群的 Mini Bus topic peers：")];
    rows.extend(group.peers.iter().map(|peer| {
        let current = if peer.conversation_key() == current_conversation_key { " *" } else { "" };
        format!("- {}: {}{current}", peer.name(), topic(peer))
    }));
    rows.extend([
        String::new(),
        host_t!(locale, "parallel：{0}", listed(&group.parallel, ", ", "默认全部 peer")),
        host_t!(locale, "chain：{0}", listed(&group.chain, " -> ", "默认注册顺序")),
        host_t!(locale, "verifier：{0}", group.verifier.clone().unwrap_or_else(|| host_t!(locale, "未设置"))),
        host_t!(locale, "crew roles：{0}", render_mini_crew_roles(group, locale)),
        format!(
            "crew: research-report (maxResearchQuestions={}, maxRevisionRounds={})",
            number_text(group.crew.max_research_questions),
            number_text(group.crew.max_revision_rounds)
        ),
    ]);
    rows.join("\n")
}

fn render_mini_crew_roles(group: &MiniBusGroupRecord, locale: Locale) -> String {
    let named = |role: &MiniBusCrewRole| group.role(*role).filter(|name| !name.is_empty()).map(|name| format!("{}={name}", role.as_str()));
    let pairs: Vec<String> = MINI_BUS_CREW_ROLES.iter().filter_map(named).collect();
    if pairs.is_empty() { host_t!(locale, "未配置") } else { pairs.join(", ") }
}

fn build_mini_chain_stage_prompt(locale: Locale, original_prompt: &str, previous_peer: &str, previous_output: &str) -> String {
    host_t!(locale, "原始任务：{0}\n\n上一阶段（{1}）输出：\n{2}\n\n请在此基础上继续处理，并返回你的结果。", original_prompt, previous_peer, previous_output)
}

/// The turn of a peer; the error is its text. An error without a text counts as
/// an empty answer, as in the original.
#[derive(Clone)]
struct MiniPeerResult {
    name: String,
    text: String,
    usage: Option<AdapterUsage>,
    error: Option<String>,
}

async fn execute_mini_peer(context: &CommandContext, peer: &MiniBusPeerRecord, prompt: impl Into<String>) -> MiniPeerResult {
    let mut turn = context.bus_turn(prompt);
    turn.chat_id = peer.chat_id();
    turn.message_thread_id = peer.message_thread_id();
    turn.conversation_key = Some(peer.conversation_key().to_owned());
    let name = peer.name().to_owned();
    match context.run_queued(peer.conversation_key(), turn).await {
        Ok(ran) => MiniPeerResult { name, text: ran.response.text, usage: ran.response.usage, error: None },
        Err(error) => MiniPeerResult { name, text: String::new(), usage: None, error: Some(error.message().to_owned()).filter(|text| !text.is_empty()) },
    }
}

#[derive(Default)]
struct ResolvedPeers {
    peers: Vec<MiniBusPeerRecord>,
    missing: Vec<String>,
    skipped_current: Vec<String>,
}

/// The named peers, or all of them without names. The conversation of the
/// command is left out.
fn resolve_configured_peers(peers: Vec<MiniBusPeerRecord>, names: &[String], current_conversation_key: &str) -> ResolvedPeers {
    if names.is_empty() {
        let peers = peers.into_iter().filter(|peer| peer.conversation_key() != current_conversation_key).collect();
        return ResolvedPeers { peers, ..ResolvedPeers::default() };
    }
    let mut resolved = ResolvedPeers::default();
    for raw_name in names {
        let name = normalize_mini_bus_peer_name(raw_name);
        // The last of two peers with one name, as in the original's `Map`.
        match name.and_then(|name| peers.iter().rev().find(|peer| peer.name() == name)) {
            None => resolved.missing.push(raw_name.clone()),
            Some(peer) if peer.conversation_key() == current_conversation_key => resolved.skipped_current.push(peer.name().to_owned()),
            Some(peer) => resolved.peers.push(peer.clone()),
        }
    }
    resolved
}

#[derive(Default)]
struct CrewRoleProblem {
    missing_roles: Vec<&'static str>,
    missing_peers: Vec<String>,
    self_roles: Vec<&'static str>,
    duplicate_peers: Vec<String>,
}

fn resolve_mini_crew_role_peers(
    group: &MiniBusGroupRecord,
    current_conversation_key: &str,
) -> Result<Vec<(MiniBusCrewRole, MiniBusPeerRecord)>, CrewRoleProblem> {
    let mut problem = CrewRoleProblem::default();
    let mut peers_by_role: Vec<(MiniBusCrewRole, MiniBusPeerRecord)> = Vec::new();
    for role in MINI_BUS_CREW_ROLES {
        let Some(peer_name) = group.role(role).filter(|name| !name.is_empty()) else {
            problem.missing_roles.push(role.as_str());
            continue;
        };
        match group.peers.iter().rev().find(|peer| peer.name() == peer_name) {
            None => problem.missing_peers.push(peer_name.to_owned()),
            Some(peer) if peer.conversation_key() == current_conversation_key => problem.self_roles.push(role.as_str()),
            Some(peer) => peers_by_role.push((role, peer.clone())),
        }
    }
    let roles_of = |name: &str| -> Vec<&str> { peers_by_role.iter().filter(|(_, peer)| peer.name() == name).map(|(role, _)| role.as_str()).collect() };
    for (index, (_, peer)) in peers_by_role.iter().enumerate() {
        let first = !peers_by_role[..index].iter().any(|(_, earlier)| earlier.name() == peer.name());
        let roles = roles_of(peer.name());
        if first && roles.len() > 1 {
            problem.duplicate_peers.push(format!("{} ({})", peer.name(), roles.join(", ")));
        }
    }
    // Four different peers: every role is there.
    if peers_by_role.len() == MINI_BUS_CREW_ROLES.len() && problem.duplicate_peers.is_empty() { Ok(peers_by_role) } else { Err(problem) }
}

fn render_mini_crew_role_problem(locale: Locale, problem: &CrewRoleProblem) -> String {
    let mut parts = Vec::new();
    if !problem.missing_roles.is_empty() {
        parts.push(host_t!(locale, "未配置角色：{0}", problem.missing_roles.join(", ")));
    }
    if !problem.missing_peers.is_empty() {
        parts.push(host_t!(locale, "找不到 peer：{0}", problem.missing_peers.join(", ")));
    }
    if !problem.self_roles.is_empty() {
        parts.push(host_t!(locale, "角色不能指向当前 topic：{0}", problem.self_roles.join(", ")));
    }
    if !problem.duplicate_peers.is_empty() {
        parts.push(host_t!(locale, "重复角色 peer：{0}", problem.duplicate_peers.join(", ")));
    }
    let separator = if locale == Locale::En { "; " } else { "；" };
    host_t!(locale, "Mini crew 配置不完整：{0}。请用 /mini role <角色> <peer> 配置。", parts.join(separator))
}

struct MiniBus<'a> {
    context: &'a CommandContext,
    locale: Locale,
    store: MiniBusStore,
}

/// `false`: the message is no `/mini` command.
pub async fn handle_mini_bus_core_command(context: &CommandContext) -> Res<bool> {
    let Some(action) = parse_mini_bus_command(&context.message.text) else { return Ok(false) };
    let mini = MiniBus { context, locale: context.locale, store: MiniBusStore::new(&context.state_dir) };
    mini.run(action).await?;
    Ok(true)
}

impl MiniBus<'_> {
    fn chat_id(&self) -> i64 {
        self.context.message.chat_id
    }

    fn conversation_key(&self) -> &str {
        &self.context.message.conversation_key
    }

    /// `sendMiniReplyAndAudit`
    async fn reply(&self, outcome: &'static str, action: &str, text: String, metadata: Value) -> Res {
        self.finish(outcome, None, action, text, metadata, obj! {}).await
    }

    /// Answers and writes down the answer's length between `before` and `after`.
    async fn finish(&self, outcome: &'static str, detail: Option<String>, action: &str, text: String, after: Value, before: Value) -> Res {
        let response_chars = len16(&text);
        self.context.say(text).await?;
        let mut metadata = obj! { "action": action };
        for part in [before, obj! { "responseChars": response_chars, "chunkCount": 1 }, after] {
            if let (Value::Object(metadata), Value::Object(part)) = (&mut metadata, part) {
                metadata.extend(part);
            }
        }
        let handled = Handled { outcome, detail, metadata: self.context.metadata("mini", metadata) };
        append_update_handle_audit_event_best_effort(self.context, handled).await;
        Ok(())
    }

    /// An answer whose length is not written down.
    async fn say_and_audit(&self, outcome: &'static str, text: String, metadata: Value) -> Res {
        self.context.say(text).await?;
        self.context.handled(outcome, self.context.metadata("mini", metadata)).await;
        Ok(())
    }

    fn unknown_peer(&self, name: &str) -> String {
        host_t!(self.locale, "未找到 Mini Bus peer {0}。", name)
    }

    async fn run(&self, action: MiniBusAction) -> Res {
        use MiniBusAction as Action;
        let kind = action.kind();
        if self.context.message.chat_type == "private" {
            let text = host_t!(self.locale, "Mini Bus 需要在群聊或话题对话中使用；跨 Bot 协作请使用 Agent Bus。");
            return self.say_and_audit("reply", text, obj! { "action": kind }).await;
        }
        match action {
            Action::Usage => self.say_and_audit("invalid", render_mini_bus_usage(self.locale), obj! {}).await,
            Action::Status | Action::CrewStatus => {
                let group = self.store.get_group(self.chat_id()).await?;
                let text = render_mini_bus_status(self.locale, &group, self.conversation_key());
                let action = if kind == "crewStatus" { "crew-status" } else { "status" };
                self.say_and_audit("success", text, obj! { "action": action }).await
            }
            Action::Order { names } | Action::Parallel { names } => self.set_order(kind, names).await,
            Action::Verifier { name } => self.set_verifier(name).await,
            Action::Role { role, name } => self.set_role(&role, &name).await,
            Action::Here { name } => self.register(&name).await,
            Action::Remove { name } => self.remove(&name).await,
            _ if maybe_reply_with_budget_exhausted(self.context).await? => Ok(()),
            Action::Crew { prompt } => self.crew(prompt).await,
            Action::Ask { name, prompt } => self.ask(&name, prompt).await,
            Action::Verify { raw } => self.verify(&raw).await,
            Action::Fan { prompt } | Action::Chain { prompt } => self.fan_or_chain(kind, prompt).await,
        }
    }

    async fn set_order(&self, kind: &str, names: Vec<String>) -> Res {
        let locale = self.locale;
        let Some(normalized) = names.iter().map(|name| normalize_mini_bus_peer_name(name)).collect::<Option<Vec<_>>>() else {
            return self.reply("invalid", kind, render_invalid_peer_name(locale), obj! {}).await;
        };
        let peers = self.store.list_peers(self.chat_id()).await?;
        let missing: Vec<String> = normalized.into_iter().filter(|name| !peers.iter().any(|peer| peer.name() == name)).collect();
        if !missing.is_empty() {
            let text = host_t!(locale, "未找到 Mini Bus peer：{0}", missing.join(", "));
            return self.reply("invalid", kind, text, obj! { "missing": missing }).await;
        }
        let (saved, text) = if kind == "order" {
            let saved = self.store.set_chain(self.chat_id(), &names).await?;
            let text = host_t!(locale, "Mini chain 顺序：{0}", saved.join(" -> "));
            (saved, text)
        } else {
            let saved = self.store.set_parallel(self.chat_id(), &names).await?;
            let text = host_t!(locale, "Mini parallel peers：{0}", saved.join(", "));
            (saved, text)
        };
        self.reply("success", kind, text, obj! { "miniTargets": saved }).await
    }

    async fn set_verifier(&self, name: Option<String>) -> Res {
        let locale = self.locale;
        if let Some(name) = &name {
            let problem = match normalize_mini_bus_peer_name(name) {
                None => Some(render_invalid_peer_name(locale)),
                Some(name) => self.store.get_peer(self.chat_id(), &name).await?.is_none().then(|| self.unknown_peer(&name)),
            };
            if let Some(problem) = problem {
                return self.reply("invalid", "verifier", problem, obj! {}).await;
            }
        }
        let verifier = self.store.set_verifier(self.chat_id(), name.as_deref()).await?;
        let text = match &verifier {
            Some(verifier) => host_t!(locale, "Mini verifier：{0}", verifier),
            None => host_t!(locale, "Mini verifier 已关闭。"),
        };
        self.reply("success", "verifier", text, obj! { "verifier" ?: verifier }).await
    }

    async fn set_role(&self, role: &str, name: &str) -> Res {
        let locale = self.locale;
        let Some(role) = normalize_mini_bus_crew_role(role) else {
            let roles: Vec<&str> = MINI_BUS_CREW_ROLES.iter().map(|role| role.as_str()).collect();
            return self.reply("invalid", "role", host_t!(locale, "角色无效。可用角色：{0}", roles.join(", ")), obj! {}).await;
        };
        let Some(name) = normalize_mini_bus_peer_name(name) else {
            return self.reply("invalid", "role", render_invalid_peer_name(locale), obj! {}).await;
        };
        let Some(peer) = self.store.get_peer(self.chat_id(), &name).await? else {
            let text = host_t!(locale, "未找到 Mini Bus peer {0}。请先在目标 topic 发送 /mini here {0}。", &name);
            return self.reply("invalid", "role", text, obj! { "role": role.as_str(), "miniTarget": name }).await;
        };
        let saved = self.store.set_role(self.chat_id(), role, peer.name()).await?;
        let text = host_t!(locale, "Mini crew role {0}：{1}", role.as_str(), &saved);
        self.reply("success", "role", text, obj! { "role": role.as_str(), "miniTarget": saved }).await
    }

    async fn register(&self, name: &str) -> Res {
        let Some(name) = normalize_mini_bus_peer_name(name) else {
            return self.reply("invalid", "here", render_invalid_peer_name(self.locale), obj! {}).await;
        };
        let peer = MiniBusPeerInput {
            name,
            chat_id: self.chat_id(),
            message_thread_id: self.context.message.message_thread_id,
            conversation_key: self.conversation_key().to_owned(),
        };
        let peer = self.store.upsert_peer(peer).await?;
        let text = host_t!(self.locale, "已注册 Mini Bus peer {0} ({1})。", peer.name(), topic(&peer));
        self.say_and_audit("success", text, obj! { "action": "here", "miniPeer": peer.name() }).await
    }

    async fn remove(&self, name: &str) -> Res {
        let Some(name) = normalize_mini_bus_peer_name(name) else {
            return self.reply("invalid", "remove", render_invalid_peer_name(self.locale), obj! {}).await;
        };
        let removed = self.store.remove_peer(self.chat_id(), &name).await?;
        let text = if removed { host_t!(self.locale, "已移除 Mini Bus peer {0}。", &name) } else { self.unknown_peer(&name) };
        self.say_and_audit("success", text, obj! { "action": "remove", "miniPeer": name, "removed": removed }).await
    }

    async fn crew(&self, prompt: String) -> Res {
        let (context, locale) = (self.context, self.locale);
        let group = self.store.get_group(self.chat_id()).await?;
        let peers = match resolve_mini_crew_role_peers(&group, self.conversation_key()) {
            Ok(peers) => peers,
            Err(problem) => {
                let text = render_mini_crew_role_problem(locale, &problem);
                let metadata = obj! {
                    "missingRoles": problem.missing_roles,
                    "missingPeers": problem.missing_peers,
                    "selfRoles": problem.self_roles,
                    "duplicatePeers": problem.duplicate_peers,
                };
                return self.reply("invalid", "crew", text, metadata).await;
            }
        };

        let peer_of = |role: MiniBusCrewRole| peers.iter().find(|(known, _)| *known == role).map(|(_, peer)| peer.name().to_owned()).unwrap_or_default();
        let crew_config = BusCrewConfig {
            coordinator: "mini".to_owned(),
            roles: BusCrewRoles {
                researcher: peer_of(MiniBusCrewRole::Researcher),
                analyst: peer_of(MiniBusCrewRole::Analyst),
                writer: peer_of(MiniBusCrewRole::Writer),
                reviewer: peer_of(MiniBusCrewRole::Reviewer),
            },
            max_research_questions: group.crew.max_research_questions as i64,
            max_revision_rounds: group.crew.max_revision_rounds as i64,
        };

        let mut crew_context = context.clone();
        crew_context.message.text = prompt;
        let shared = Rc::new((crew_context.clone(), peers));
        // One turn per conversation at a time: research questions all go to one peer.
        let queues: Rc<RefCell<HashMap<&str, Chain>>> = Rc::default();
        let delegate_role: CrewRoleDelegate = Rc::new(move |input| {
            let shared = shared.clone();
            let queue = queues.borrow_mut().entry(input.role).or_default().clone();
            Box::pin(async move {
                let CrewRoleInput { role, target_name, prompt, .. } = input;
                let turn = async move {
                    let peer = shared.1.iter().find(|(known, _)| known.as_str() == role).map(|(_, peer)| peer);
                    let peer = peer.ok_or_else(|| JsError::new(format!("no peer for {role}")))?;
                    Ok(execute_mini_peer(&shared.0, peer, prompt).await)
                };
                let result = queue.push(turn).await?;
                match result.error {
                    Some(error) => Err(JsError::new(format!("{target_name}: {error}"))),
                    None => Ok(CrewRoleReply { text: result.text, usage: result.usage }),
                }
            })
        });
        let options = CrewWorkflow {
            crew_config: Some(crew_config),
            coordinator_name: Some("mini".to_owned()),
            active_run_key: Some(format!("{}:{}:mini-crew", context.state_dir, self.conversation_key())),
            delegate_role: Some(delegate_role),
            audit_command: Some("mini"),
            audit_metadata: obj! { "action": "crew" },
            agent_bus: false,
        };
        handle_crew_core_workflow(&crew_context, options).await?;
        Ok(())
    }

    async fn ask(&self, name: &str, prompt: String) -> Res {
        let (context, locale) = (self.context, self.locale);
        let Some(peer) = self.store.get_peer(self.chat_id(), name).await? else {
            return self.reply("invalid", "ask", self.unknown_peer(name), obj! { "miniTarget": name }).await;
        };
        if peer.conversation_key() == self.conversation_key() {
            let text = host_t!(locale, "不能委托给当前 topic 自己。");
            return self.reply("invalid", "ask", text, obj! { "miniTarget": peer.name(), "selfTarget": true }).await;
        }

        context.say(host_t!(locale, "正在询问 Mini topic {0}...", peer.name())).await?;
        let result = execute_mini_peer(context, &peer, prompt).await;
        if let Some(usage) = &result.usage {
            record_turn_usage_and_budget_audit(context, Some(usage)).await?;
        }
        let text = match &result.error {
            Some(error) => format!("[{}] Error: {error}", result.name),
            None => format!("[{}]\n\n{}", result.name, render_non_empty_mini_text(&result.text, locale)),
        };
        let outcome = if result.error.is_some() { "error" } else { "success" };
        self.finish(outcome, result.error, "ask", text, obj! {}, obj! { "miniTarget": peer.name() }).await
    }

    async fn verify(&self, raw: &str) -> Res {
        let (context, locale) = (self.context, self.locale);
        let group = self.store.get_group(self.chat_id()).await?;
        let known = |name: &str| group.peers.iter().find(|peer| peer.name() == name);
        // `/mini verify <peer> <prompt>` names the verifier for this one task.
        let chosen = raw.split_once(' ').and_then(|(candidate, rest)| Some((known(&normalize_mini_bus_peer_name(candidate)?)?, rest)));
        let (verifier, prompt) = match chosen {
            Some((peer, rest)) => (Some(peer), rest),
            None => (group.verifier.as_deref().and_then(known), raw),
        };
        let Some(verifier) = verifier else {
            let text = host_t!(locale, "未设置 Mini verifier。请先发送 /mini verifier <名称>，或使用 /mini verify <名称> <提示>。");
            return self.reply("invalid", "verify", text, obj! {}).await;
        };
        let name = verifier.name();
        if verifier.conversation_key() == self.conversation_key() {
            let text = host_t!(locale, "Mini verifier 不能是当前 topic 自己。");
            return self.reply("invalid", "verify", text, obj! { "verifier": name, "selfTarget": true }).await;
        }

        context.say(host_t!(locale, "正在执行...")).await?;
        let ran = async {
            let current = context.run(context.turn(prompt)).await?.response;
            if current.usage.is_some() {
                record_turn_usage_and_budget_audit(context, current.usage.as_ref()).await?;
            }
            context.say(host_t!(locale, "正在让 Mini verifier {0} 检查...", name)).await?;
            let question = host_t!(locale, "请验证以下回复的正确性和质量：\n\n原始问题：{0}\n\n回复：{1}", prompt, &current.text);
            let verified = execute_mini_peer(context, verifier, question).await;
            if verified.usage.is_some() {
                record_turn_usage_and_budget_audit(context, verified.usage.as_ref()).await?;
            }
            if let Some(error) = verified.error {
                return Err(JsError::new(format!("{name}: {error}")));
            }
            let heading = host_t!(locale, "[当前 topic 的回复]");
            let text = [&*heading, &current.text, "", "---", "", &format!("[Mini verifier: {name}]"), &verified.text].join("\n");
            self.finish("success", None, "verify", text, obj! {}, obj! { "verifier": name }).await
        };
        if let Err(error) = ran.await {
            context.say(host_t!(locale, "Mini verify 失败：{0}", error.message())).await?;
            context.failed(error.message().to_owned(), context.metadata("mini", obj! { "action": "verify", "verifier": name })).await;
        }
        Ok(())
    }

    async fn fan_or_chain(&self, kind: &str, prompt: String) -> Res {
        let locale = self.locale;
        let group = self.store.get_group(self.chat_id()).await?;
        let names = if kind == "fan" { &group.parallel } else { &group.chain };
        let resolved = resolve_configured_peers(group.peers, names, self.conversation_key());
        if !resolved.missing.is_empty() {
            let text = host_t!(locale, "Mini Bus 配置引用了不存在的 peer：{0}", resolved.missing.join(", "));
            return self.reply("invalid", kind, text, obj! { "missing": resolved.missing }).await;
        }
        if resolved.peers.is_empty() {
            return self.reply("invalid", kind, render_no_mini_peers(locale), obj! {}).await;
        }
        if !resolved.skipped_current.is_empty() {
            let text = host_t!(locale, "已跳过当前 mini {0} 的 topic：{1}", kind, resolved.skipped_current.join(", "));
            self.context.say(text).await?;
        }
        if kind == "fan" { self.fan(resolved, prompt).await } else { self.chain(resolved, prompt).await }
    }

    async fn fan(&self, resolved: ResolvedPeers, prompt: String) -> Res {
        let (context, locale) = (self.context, self.locale);
        let peers = &resolved.peers;
        context.say(host_t!(locale, "正在并行查询 {0} 个 Mini topic...", peers.len())).await?;
        let results = join_all(peers.iter().map(|peer| execute_mini_peer(context, peer, prompt.as_str()))).await;
        for result in results.iter().filter(|result| result.usage.is_some()) {
            record_turn_usage_and_budget_audit(context, result.usage.as_ref()).await?;
        }
        let sections: Vec<String> = results
            .iter()
            .map(|result| match &result.error {
                Some(error) => format!("[{}] Error: {error}", result.name),
                None => format!("[{}]\n{}", result.name, render_non_empty_mini_text(&result.text, locale)),
            })
            .collect();
        let error_count = results.iter().filter(|result| result.error.is_some()).count();
        let before = obj! { "miniTargets": names(peers), "skippedCurrent": resolved.skipped_current, "errorCount": error_count };
        let outcome = if error_count > 0 { "error" } else { "success" };
        self.finish(outcome, None, "fan", sections.join("\n\n---\n\n"), obj! {}, before).await
    }

    async fn chain(&self, resolved: ResolvedPeers, prompt: String) -> Res {
        let (context, locale) = (self.context, self.locale);
        let peers = &resolved.peers;
        context.say(host_t!(locale, "正在串联 {0} 个 Mini topic...", peers.len())).await?;
        let targets = obj! { "miniTargets": names(peers), "skippedCurrent": resolved.skipped_current };
        let ran = async {
            let mut stage_prompt = prompt.clone();
            let mut sections = Vec::new();
            for (index, peer) in peers.iter().enumerate() {
                let result = execute_mini_peer(context, peer, stage_prompt).await;
                if let Some(error) = result.error {
                    return Err(JsError::new(format!("{}: {error}", peer.name())));
                }
                if result.usage.is_some() {
                    record_turn_usage_and_budget_audit(context, result.usage.as_ref()).await?;
                }
                let stage_text = render_non_empty_mini_text(&result.text, locale);
                sections.push(host_t!(locale, "[Mini 链路阶段 {0}: {1}]\n{2}", index + 1, peer.name(), &stage_text));
                stage_prompt = build_mini_chain_stage_prompt(locale, &prompt, peer.name(), &stage_text);
            }
            let mut before = targets.clone();
            before["stageCount"] = peers.len().into();
            self.finish("success", None, "chain", sections.join("\n\n---\n\n"), obj! {}, before).await
        };
        if let Err(error) = ran.await {
            context.say(host_t!(locale, "Mini 串联执行失败：{0}", error.message())).await?;
            let mut metadata = obj! { "action": "chain" };
            if let (Value::Object(metadata), Value::Object(targets)) = (&mut metadata, targets) {
                metadata.extend(targets);
            }
            context.failed(error.message().to_owned(), context.metadata("mini", metadata)).await;
        }
        Ok(())
    }
}

fn names(peers: &[MiniBusPeerRecord]) -> Vec<&str> {
    peers.iter().map(MiniBusPeerRecord::name).collect()
}
