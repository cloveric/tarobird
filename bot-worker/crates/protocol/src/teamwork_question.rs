//! `src/client-protocol/teamwork-question.ts`
use tb_js::hash::uuid;
use tb_js::json::ValueExt;
use tb_js::string::{head16, trim};
use tb_js::time::now_ms;
use tb_js::{Map, Value, re};
use tb_locale::LocaleArg;

use crate::teamwork::{ResolutionStrategy, TEAMWORK_OWNER_CONFIRMATION_MARKER, TeamworkQuestionPolicy, TeamworkResolvedQuestion};

/// The recorded turn that a Bot works on by itself for a workflow.
#[derive(Clone, Debug, PartialEq)]
pub struct TeamworkAutonomousTurnContext {
    pub run_id: String,
    pub node_id: String,
    pub policy: TeamworkQuestionPolicy,
    pub goal: Option<String>,
    pub upstream_summary: Option<String>,
    pub node_label: Option<String>,
    pub started_at: i64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct NormalizedTeamworkQuestionOption {
    pub label: String,
    pub description: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct NormalizedTeamworkQuestion {
    pub header: String,
    pub question: String,
    pub multi_select: bool,
    pub required: bool,
    pub allow_free_text: bool,
    /// Any whole number, as `Number.isInteger` accepts it.
    pub min_selections: Option<f64>,
    pub max_selections: Option<f64>,
    pub options: Vec<NormalizedTeamworkQuestionOption>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct AutonomousQuestionResolution {
    /// Question text to answer.
    pub answers: Map<String, Value>,
    pub form_values: Map<String, Value>,
    pub summary_text: String,
    pub records: Vec<TeamworkResolvedQuestion>,
}

/// What the resolver may use besides the card itself.
#[derive(Clone, Copy, Debug, Default)]
pub struct ResolveContext<'a> {
    pub node_id: Option<&'a str>,
    pub node_label: Option<&'a str>,
    pub upstream_answer_text: Option<&'a str>,
    pub conversation_id: Option<&'a str>,
}

impl<'a> From<&'a TeamworkAutonomousTurnContext> for ResolveContext<'a> {
    fn from(turn: &'a TeamworkAutonomousTurnContext) -> Self {
        Self { node_id: Some(&turn.node_id), node_label: turn.node_label.as_deref(), ..Self::default() }
    }
}

fn is_recommended(label: &str) -> bool {
    re!(r"(?:\(\s*(?:recommended|推荐|推奨)\s*\)|（\s*(?:recommended|推荐|推奨)\s*）)\s*$", "i").test(label)
}

fn is_negated_recommendation(text: &str) -> bool {
    re!(r"\b(?:not|never|isn.t)\s+(?:(?:the|a|generally|usually|currently)\s+)*(?:recommended|default)\b|\bunrecommended\b|(?:不(?:予|再|作|太|是|做|为)?|非|勿|别)(?:推荐|建议|默认|首选)", "i").test(text)
}

/// Structured signal for cards that need the owner's own answer. The node prompt tells Bots to put
/// `TEAMWORK_OWNER_CONFIRMATION_MARKER` at the start of the question card's header (or of the question
/// text when the tool has no header) for side effects such as publishing, sending, deleting, paying,
/// pushing, merging or making something public. Marked cards are never auto-answered under any policy.
/// Engines and models may swap in full-width brackets or add spaces.
pub fn has_teamwork_owner_confirmation_marker(text: &str) -> bool {
    re!(&format!(r"[\[［【]\s*{}\s*[\]］】]", TEAMWORK_OWNER_CONFIRMATION_MARKER.trim_matches(['[', ']']))).test(text)
}

fn is_irreversible(text: &str) -> bool {
    re!(r"不可逆|无法撤销|无法恢复|不可撤回|永久生效|外部副作用|\b(?:irreversible|cannot\s+be\s+undone|can't\s+be\s+undone|destructive\s+action)\b|取り消せません|元に戻せません", "i").test(text)
}

// Tool-call permission / consent elicitations (such as Codex MCP tool consent cards)
// must never be auto-approved under auto_resolve or upstream_resolve.
fn is_tool_consent_option(label: &str) -> bool {
    re!(r"^(?:允许本次|本会话允许|始终允许|永久允许|仅本次允许|本次允许|allow\s+once|allow\s+this\s+time|allow\s+(?:for\s+)?(?:this\s+)?session|always\s+allow|今回のみ許可|このセッションで許可|常に許可)(?:$|[\s,，。.:：!！/（(])", "i").test(label)
}

fn is_tool_consent_context(text: &str) -> bool {
    re!(r"(?:^|\n)\s*(?:MCP\s*服务|MCP\s*server|工具声明的风险级别)\s*[:：]|持续授权|codex_approval_kind|\b(?:mcp[_ ]tool[_ ]call|tool[_ ]call\s+consent|permission\s+(?:request|approval|consent))\b", "i").test(text)
}

fn is_permission_allow(label: &str) -> bool {
    re!(r"^(?:allow|approve|grant|authorize|permit|允许|批准|授权|放行|許可(?:する)?|承認(?:する)?)$", "i").test(label)
}

fn is_permission_deny(label: &str) -> bool {
    re!(r"^(?:deny|reject|decline|refuse|disallow|cancel|拒绝|驳回|不允许|取消|拒否(?:する)?|キャンセル)$", "i").test(label)
}

/// Conservative fallback for cards a Bot forgot to mark: only an option label that itself confirms a
/// side effect (such as 「确认发布」, "Yes, make it public" or "Send now"). Topic words in the header,
/// question or descriptions are deliberately ignored, so routine choices that merely mention
/// publishing, deleting or paying stay auto-answerable. Anything subtler relies on the marker.
fn is_explicit_side_effect(label: &str) -> bool {
    re!(
        r"^(?:确认|确定|立即|马上|现在)(?:直接|立即|马上|现在)?(?:发布|发表|发帖|发送|发出|发|推送|上传|上线|部署|公开|删除|删|清空|销毁|支付|付款|转账|购买|下单|合并|提交)|^(?:yes|confirm|ok|okay|go\s+ahead)\b[\s,:;-]*(?:and\s+)?(?:publish|post|send|e-?mail|delete|remove|wipe|destroy|pay|purchase|buy|transfer|charge|push|force[- ]?push|merge|deploy|release|ship|submit|go\s+live|make\s+(?:it|this|the\s+\S+)\s+public)\b|^(?:publish|post|send|delete|pay|push|deploy|merge|release|ship)\s+(?:it\s+)?(?:now|permanently)\b|^(?:pay|charge|transfer)\s+(?:[$€£¥]\s*)?\d|^(?:はい[、,\s]*|今すぐ)(?:公開|投稿|送信|削除|支払|購入|デプロイ|リリース)",
        "i"
    )
    .test(label)
}

fn strip_option_tag(label: &str) -> String {
    trim(&re!(r"\s*[(（](?:recommended|推荐|推奨|default|默认)[)）]\s*$", "i").replace(trim(label), "")).to_owned()
}

// A recommendation on an explicit confirm-or-cancel prompt is not the owner's
// authorization. Do not infer consent requests from topic words or descriptions.
fn is_personal_confirmation(label: &str) -> bool {
    re!(r"^(?:我(?:本人)?确认|I (?:personally )?confirm|私が承認します)[。.！!]?$", "i").test(label)
        || re!(r"^(?:force[- ]?)?push to [\w.-]+\/[\w.-]+(?:\/[\w.-]+)*$", "i").test(label)
}

fn is_consent_question(header_and_question: &str, option_labels: &[&str]) -> bool {
    if is_tool_consent_context(header_and_question) {
        return true;
    }
    let labels: Vec<String> = option_labels.iter().map(|label| strip_option_tag(label)).filter(|label| !label.is_empty()).collect();
    if labels.iter().any(|label| is_tool_consent_option(label)) {
        return true;
    }
    if labels.len() < 2 || !labels.iter().any(|label| is_permission_deny(label)) {
        return false;
    }
    labels.iter().any(|label| is_personal_confirmation(label))
        || labels.iter().any(|label| is_permission_allow(label)) && labels.iter().all(|label| is_permission_allow(label) || is_permission_deny(label))
}

/// Detect whether a single question must wait for the owner's own answer: it carries
/// `TEAMWORK_OWNER_CONFIRMATION_MARKER`, asks for explicit consent, states that the
/// action is irreversible, or offers an option that explicitly confirms a side effect.
/// Such cards must never be auto-answered.
pub fn is_side_effect_confirmation_question(question: &NormalizedTeamworkQuestion, card_title: Option<&str>) -> bool {
    let texts = [card_title.unwrap_or(""), &question.header, &question.question];
    let header_and_question = texts.into_iter().filter(|part| !trim(part).is_empty()).collect::<Vec<_>>().join("\n");
    if has_teamwork_owner_confirmation_marker(&header_and_question) {
        return true;
    }
    let labels: Vec<&str> = question.options.iter().map(|option| option.label.as_str()).collect();
    let descriptions = question.options.iter().filter_map(|option| option.description.as_deref()).filter(|text| !text.is_empty());
    let everything: Vec<&str> = [header_and_question.as_str()].into_iter().chain(labels.iter().copied()).chain(descriptions).collect();
    is_irreversible(&everything.join("\n"))
        || is_consent_question(&header_and_question, &labels)
        || labels.iter().any(|label| is_explicit_side_effect(&strip_option_tag(label)))
}

/// `value[key]` as text that is more than white space, trimmed.
fn filled<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.str_prop(key).map(trim).filter(|text| !text.is_empty())
}

/// Detect whether an AskUserQuestion payload contains any card that must pause for the owner under
/// every policy: one marked with `TEAMWORK_OWNER_CONFIRMATION_MARKER`, a tool-consent card, or
/// one the conservative fallback recognizes as a side-effect confirmation.
pub fn is_side_effect_confirmation_card(tool_input: &Value) -> bool {
    let questions = normalize_questions_from_tool_input(tool_input);
    if questions.is_empty() {
        let texts = ["title", "header", "question", "prompt"].into_iter().filter_map(|key| tool_input.str_prop(key));
        let fallback = texts.filter(|text| !trim(text).is_empty()).collect::<Vec<_>>().join("\n");
        return !fallback.is_empty() && (has_teamwork_owner_confirmation_marker(&fallback) || is_irreversible(&fallback) || is_tool_consent_context(&fallback));
    }
    let card_title = filled(tool_input, "title");
    questions.iter().any(|question| is_side_effect_confirmation_question(question, card_title))
}

fn make_id(prefix: &str) -> String {
    let id = uuid().replace('-', "");
    format!("{prefix}_{}", &id[..16])
}

/// Provenance Core attaches to answers it picks under `auto_resolve`, so the Bot never reads them as the owner's.
pub const TEAMWORK_AUTO_RESOLVE_ANSWER_NOTE: &str = "auto-selected by the Team work workflow's auto-resolve policy, not by the owner; not owner confirmation";

/// `Number.isInteger(value[key]) ? value[key] : undefined`
fn integer(value: &Value, key: &str) -> Option<f64> {
    value.f64_prop(key).filter(|number| number.fract() == 0.0)
}

fn normalize_option(option: &Value) -> Option<NormalizedTeamworkQuestionOption> {
    let label = match option {
        Value::String(text) => trim(text),
        record => filled(record, "label").or_else(|| filled(record, "value"))?,
    };
    (!label.is_empty()).then(|| NormalizedTeamworkQuestionOption { label: label.to_owned(), description: filled(option, "description").map(str::to_owned) })
}

fn normalize_questions_from_tool_input(tool_input: &Value) -> Vec<NormalizedTeamworkQuestion> {
    let questions = match tool_input.arr_prop("questions") {
        Some(questions) => questions.as_slice(),
        None if tool_input.str_prop("question").is_some() => std::slice::from_ref(tool_input),
        None => &[],
    };
    let objects = questions.iter().enumerate().filter(|(_, raw)| raw.is_object() || raw.is_array());
    objects
        .map(|(index, raw)| {
            let numbered = || format!("Question {}", index + 1);
            let question = filled(raw, "question").or_else(|| filled(raw, "prompt"));
            NormalizedTeamworkQuestion {
                header: filled(raw, "header").map_or_else(numbered, str::to_owned),
                question: question.map_or_else(numbered, str::to_owned),
                multi_select: raw.bool_prop("multiSelect") == Some(true),
                required: raw.bool_prop("required") != Some(false),
                allow_free_text: raw.bool_prop("allowFreeText") != Some(false),
                min_selections: integer(raw, "minSelections"),
                max_selections: integer(raw, "maxSelections"),
                options: raw.arr_prop("options").into_iter().flatten().filter_map(normalize_option).collect(),
            }
        })
        .collect()
}

fn recommended_indices(question: &NormalizedTeamworkQuestion) -> Vec<usize> {
    let recommended = |option: &NormalizedTeamworkQuestionOption| {
        let text = [Some(option.label.as_str()), option.description.as_deref()].into_iter().flatten().collect::<Vec<_>>().join(" ");
        is_recommended(&option.label) && !is_negated_recommendation(&text)
    };
    let choices: Vec<usize> = question.options.iter().enumerate().filter(|(_, option)| recommended(option)).map(|(index, _)| index).collect();
    let count = choices.len() as f64;
    let (min, max) =
        if question.multi_select { (question.min_selections.unwrap_or(1.0).max(1.0), question.max_selections.unwrap_or(count)) } else { (1.0, 1.0) };
    if count >= min && count <= max { choices } else { Vec::new() }
}

/// Match a live upstream Bot's text answer against preset question options.
pub fn match_upstream_answer_to_options(upstream_reply: &str, options: &[NormalizedTeamworkQuestionOption], multi_select: bool) -> Vec<usize> {
    let reply = trim(upstream_reply);
    if reply.is_empty() || options.is_empty() {
        return Vec::new();
    }
    let lower = reply.to_lowercase();
    let clean = |text: &str| {
        let text = trim(text).to_lowercase();
        trim(&re!(r"\s*[(（](?:recommended|推荐|默认)[)）]\s*$", "i").replace(&text, "")).to_owned()
    };
    let matching =
        |test: &dyn Fn(&str) -> bool| -> Vec<usize> { options.iter().enumerate().filter(|(_, option)| test(&option.label)).map(|(index, _)| index).collect() };
    let answer = clean(&lower);
    let exact = matching(&|label| clean(label) == answer);
    if exact.len() == 1 {
        return exact;
    }
    if re!(r"\b(?:not|don.t|never|except)\b|不要|不选|排除|别选", "i").test(reply) {
        return Vec::new();
    }
    let named = matching(&|label| lower.contains(&trim(label).to_lowercase()));
    if named.len() == 1 || multi_select && !named.is_empty() {
        return named;
    }
    // 2. Explicit ordinal reference like "选项 2", "第2项", "Option 2", "#2", or leading "2."
    let ordinals = re!(r"(?:选项|第|option\s*|choice\s*|#)\s*(\d+)|^\s*(\d+)[\.\)）、]", "im");
    let mut matched: Vec<usize> = ordinals
        .find_iter(reply)
        .filter_map(|found| found.get(1).or_else(|| found.get(2))?.parse::<usize>().ok())
        .filter(|number| (1..=options.len()).contains(number))
        .map(|number| number - 1)
        .collect();
    if !multi_select {
        matched.truncate(1);
    }
    matched.sort_unstable();
    matched.dedup();
    matched
}

/// Deterministically resolve an AskUserQuestion payload without human interruption.
/// Cards that must wait for the owner (`is_side_effect_confirmation_card`) are never auto-answered.
pub fn resolve_autonomous_ask_user_question(tool_input: &Value, context: ResolveContext) -> AutonomousQuestionResolution {
    let mut out = AutonomousQuestionResolution::default();
    if is_side_effect_confirmation_card(tool_input) {
        return out;
    }
    let now = now_ms();
    let node_id = context.node_id.unwrap_or("tw_node");
    let upstream = context.upstream_answer_text.map(trim).filter(|text| !text.is_empty());

    for (index, question) in normalize_questions_from_tool_input(tool_input).into_iter().enumerate() {
        let field = format!("q{index}");
        let labels = |chosen: &[usize]| {
            chosen.iter().filter_map(|index| question.options.get(*index)).map(|option| option.label.as_str()).collect::<Vec<_>>().join(", ")
        };
        let form_value = |chosen: &[usize]| -> Value {
            let texts: Vec<Value> = chosen.iter().map(|index| index.to_string().into()).collect();
            if question.multi_select { texts.into() } else { texts.into_iter().next().unwrap_or_default() }
        };
        let decided = upstream.and_then(|answer| {
            let matched = match_upstream_answer_to_options(answer, &question.options, question.multi_select);
            if question.options.is_empty() {
                let answer = head16(answer, 3500).to_owned();
                Some((answer.clone(), format!("{field}_other"), answer.into()))
            } else {
                (!matched.is_empty()).then(|| (labels(&matched), field.clone(), form_value(&matched)))
            }
        });
        let (chosen_answer, strategy, rationale, assumption) = if let Some((answer, field, value)) = decided {
            out.form_values.insert(field, value);
            let assumption = format!("Upstream Bot decided \"{}\" for \"{}\".", head16(&answer, 120), question.header);
            (answer, ResolutionStrategy::UpstreamAnswer, "Resolved directly from live upstream Bot decision.", assumption)
        } else {
            let chosen = recommended_indices(&question);
            if chosen.is_empty() {
                return AutonomousQuestionResolution::default();
            }
            out.form_values.insert(field, form_value(&chosen));
            let assumption = format!("Used the recommendation for \"{}\".", question.header);
            (labels(&chosen), ResolutionStrategy::RecommendedOption, "Selected the explicitly recommended option.", assumption)
        };
        out.answers.insert(question.question.clone(), chosen_answer.as_str().into());
        out.records.push(TeamworkResolvedQuestion {
            id: make_id("twq"),
            node_id: node_id.to_owned(),
            node_label: context.node_label.unwrap_or(node_id).to_owned(),
            conversation_id: context.conversation_id.filter(|id| !id.is_empty()).map(str::to_owned),
            header: question.header,
            question: question.question,
            chosen_answer,
            rationale: rationale.to_owned(),
            assumptions: vec![assumption],
            strategy,
            resolved_at: now,
        });
    }
    let lines: Vec<String> = out.records.iter().map(|record| format!("- **{}**: {}", record.header, record.chosen_answer)).collect();
    out.summary_text = lines.join("\n");
    out
}

/// A missing locale means Chinese.
pub fn format_autonomous_question_audit_markdown(records: &[TeamworkResolvedQuestion], locale: impl LocaleArg) -> String {
    if records.is_empty() {
        return String::new();
    }
    let chinese = locale.tag().is_none_or(|tag| tag.to_lowercase().starts_with("zh"));
    let count = records.len();
    let heading = if chinese {
        format!("**Team work 自动代答（{count} 项）** · 已按自主策略继续执行，避免工作流中断")
    } else {
        format!("**Team work Auto-Resolved ({count})** · Continued autonomously without stalling the workflow")
    };
    let lines = records.iter().map(|item| {
        let header = if !item.header.is_empty() {
            item.header.as_str()
        } else if chinese {
            "问题"
        } else {
            "Question"
        };
        let (question, answer, strategy) = (&item.question, &item.chosen_answer, item.strategy);
        if chinese {
            let reason = match strategy {
                ResolutionStrategy::RecommendedOption => "推荐选项",
                ResolutionStrategy::UpstreamAnswer => "上游上下文代答",
                ResolutionStrategy::DefaultOption => "默认可行选项",
                ResolutionStrategy::ContextualSynthesis => "自主默认假设",
            };
            format!("- **{header}**：{question}\n  - 自动采纳：**{answer}**（{reason}）")
        } else {
            format!("- **{header}**: {question}\n  - Auto-selected: **{answer}** ({strategy})")
        }
    });
    [heading].into_iter().chain(lines).collect::<Vec<_>>().join("\n")
}
