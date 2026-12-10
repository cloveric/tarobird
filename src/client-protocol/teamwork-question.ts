import {
  type TeamworkQuestionPolicy,
  type TeamworkResolvedQuestion,
} from "./teamwork.js";

export interface TeamworkAutonomousTurnContext {
  runId: string;
  nodeId: string;
  policy: TeamworkQuestionPolicy;
  goal?: string;
  upstreamSummary?: string;
  nodeLabel?: string;
  startedAt: number;
}

export interface NormalizedTeamworkQuestionOption {
  label: string;
  description?: string;
}

export interface NormalizedTeamworkQuestion {
  header: string;
  question: string;
  multiSelect: boolean;
  required: boolean;
  allowFreeText: boolean;
  minSelections?: number;
  maxSelections?: number;
  options: NormalizedTeamworkQuestionOption[];
}

export interface AutonomousQuestionResolution {
  answers: Record<string, string>;
  formValues: Record<string, string | string[]>;
  summaryText: string;
  records: TeamworkResolvedQuestion[];
}

const RECOMMENDED_PATTERN = /(?:\(\s*(?:recommended|推荐|推奨)\s*\)|（\s*(?:recommended|推荐|推奨)\s*）)\s*$/i;
const NEGATED_RECOMMENDATION = /\b(?:not|never|isn.t)\s+(?:(?:the|a|generally|usually|currently)\s+)*(?:recommended|default)\b|\bunrecommended\b|(?:不(?:予|再|作|太|是|做|为)?|非|勿|别)(?:推荐|建议|默认|首选)/i;
const HTTP_METHOD_LABEL_PATTERN = /^(?:GET|POST|PUT|PATCH|DELETE|HEAD|OPTIONS)$/;

const IRREVERSIBLE_PATTERN = /不可逆|无法撤销|无法恢复|不可撤回|永久生效|外部副作用|\b(?:irreversible|cannot\s+be\s+undone|can't\s+be\s+undone|destructive\s+action)\b|取り消せません|元に戻せません/i;

// Tool-call permission / consent elicitations (such as Codex MCP tool consent cards)
// must never be auto-approved under auto_resolve or upstream_resolve.
const TOOL_CONSENT_OPTION_PATTERN = /^(?:允许本次|本会话允许|始终允许|永久允许|仅本次允许|本次允许|allow\s+once|allow\s+this\s+time|allow\s+(?:for\s+)?(?:this\s+)?session|always\s+allow|今回のみ許可|このセッションで許可|常に許可)(?:$|[\s,，。.:：!！/（(])/i;
const TOOL_CONSENT_CONTEXT_PATTERN = /(?:^|\n)\s*(?:MCP\s*服务|MCP\s*server|工具声明的风险级别)\s*[:：]|持续授权|codex_approval_kind|\b(?:mcp[_ ]tool[_ ]call|tool[_ ]call\s+consent|permission\s+(?:request|approval|consent))\b/i;
const PERMISSION_ALLOW_OPTION_PATTERN = /^(?:allow|approve|grant|authorize|permit|允许|批准|授权|放行|許可(?:する)?|承認(?:する)?)$/i;
const PERMISSION_DENY_OPTION_PATTERN = /^(?:deny|reject|decline|refuse|disallow|cancel|拒绝|驳回|不允许|取消|拒否(?:する)?|キャンセル)$/i;

// Concrete side-effect domains that must always pause for the owner's own confirmation:
// publish/deploy publicly, send/email/notify externally, delete/destroy/wipe/revoke, pay/purchase/transfer/charge.
const SIDE_EFFECT_ACTION_PATTERN = new RegExp(
  [
    // Publish / post publicly / deploy to production / force push
    "发布|发表|发帖|发微博|发推特|发朋友圈|发动态|发小红书|发抖音|发公众号|发(?:到|至|往|给|出去)|推送(?:到|至|给)|上传(?:到|至)|投稿|上架|正式上线|部署到?(?:生产|线上|正式)|对外公开|公开发布|公开发表|群发",
    "\\b(?:publish(?:es|ing|ed)?(?!\\s*\\/\\s*sub)|unpublish(?:es|ing|ed)?|republish(?:es|ing|ed)?|tweet(?:s|ing)?|retweet(?:s|ing)?|goes?\\s+live|broadcast(?:s|ing)?|force[- ]?push(?:es|ing)?|git\\s+push\\s+(?:--force(?:-with-lease)?|-f)|deploy(?:s|ing|ment)?\\b.{0,40}\\b(?:prod(?:uction)?|live|release)|ships?\\b.{0,30}\\bto\\s+prod(?:uction)?|push(?:es|ing)?\\b.{0,30}\\bto\\s+(?:prod(?:uction)?|live)|post(?:s|ing)?\\s+(?:this|it|now|live|publicly)|upload(?:s|ing)?\\s+(?:publicly|to\\s+(?:youtube|tiktok|bilibili|xiaohongshu|instagram|x|twitter|npm|pypi|app\\s*store|play\\s*store)))\\b",
    // Keep non-word-ending patterns outside trailing `\b` so CJK targets (e.g. "Post to 小红书?") match.
    "\\bpost(?:s|ing)?\\s+to\\s+\\S+",
    "\\bupload(?:s|ing)?\\s+to\\s+(?:小红书|抖音|公众号|微博|B站|b站|快手|视频号)",
    "公開(?:する|します|して|確認)?|投稿(?:する|します|して|確認)?|配信(?:する|します|して|確認)?|本番(?:へ|に)?デプロイ|リリース(?:する|します|して|確認)",

    // Send / email / message / notify externally
    "发送|发邮件|发短信|发私信|发消息|外发|寄出|投递|转发给|抄送给|回复(?:客户|对方|用户|邮件)",
    "\\b(?:send(?:s|ing)?|email(?:s|ing)?\\s+(?:this|it|now|the\\b|to\\b|clients?|customers?|team|users?|all|everyone|recipients?)|mail(?:s|ing)?\\s+(?:this|it|now|the\\b|to\\b)|notif(?:y|ies|ying)\\s+(?:users?|customers?|clients?|team|all|everyone|recipients?)|forward(?:s|ing)?\\s+(?:this|the|it)\\s+(?:email|message)|repl(?:y|ies|ying)\\s+to\\s+(?:the\\s+)?(?:customer|client|recipient|sender|email))\\b",
    "送信(?:する|します|して|確認)?|送付(?:する|します|して|確認)?|メール(?:を)?送|通知(?:する|します|して|確認)",

    // Delete / wipe / destroy / purge / drop / revoke
    "删(?:除|掉|了|库|表)|移除|清空|清除|销毁|擦除|永久删除|彻底删除|注销|解绑|吊销|撤销授权|作废|撤回|覆盖(?:生产|线上|远端|远程)|强制推送",
    "\\b(?:delet(?:e|es|ing|ion)|purg(?:e|es|ing)|wip(?:e|es|ing)|destroy(?:s|ing)?|eras(?:e|es|ing)|truncat(?:e|es|ing)|revok(?:e|es|ing)|terminat(?:e|es|ing)|drop(?:s|ping)?\\b.{0,30}\\b(?:table|database|db|schema|collection|index)|permanently\\s+removes?|removes?\\s+(?:permanently|all|remote|account|user|branch|tag|repo|files?|records?|data)|rm\\s+-rf|overwrites?\\b.{0,30}\\b(?:prod(?:uction)?|remote|live))\\b",
    "削除(?:する|します|して|確認)?|完全削除|消去(?:する|します|して|確認)?|破棄(?:する|します|して|確認)?|解約(?:する|します|して|確認)?|アカウント削除",

    // Pay / purchase / billing / transfer money / place order
    "付款|支付|付费|扣款|扣费|转账|打款|汇款|下单|提交订单|确认订单|购买|买单|结账|充值|续费|提现|退款|付费订阅|开通会员|产生费用",
    "\\b(?:pay(?:s|ing|ment)?|purchas(?:e|es|ing)|buy(?:s|ing)?|checkout|check\\s+out|refund(?:s|ing)?|withdraw(?:s|ing|al)?|donat(?:e|es|ing)|places?\\s+(?:the\\s+|an?\\s+)?order|submits?\\s+(?:the\\s+|an?\\s+)?order|confirms?\\s+(?:the\\s+|an?\\s+)?order|charg(?:e|es|ing)\\s+(?:the\\s+)?(?:card|account|customer|user)|bill(?:s|ing)?\\s+(?:the\\s+)?(?:card|account|customer|user)|transfer(?:s|ring)?\\s+(?:money|funds?|balance)|wires?\\s+(?:money|funds?)|authorizes?\\s+(?:payment|charge)|paid\\s+subscription)\\b",
    "\\b(?:charg(?:e|es|ing)|bill(?:s|ing)?|transfer(?:s|ring)?)\\s+(?:the\\s+)?(?:[$€£¥]\\s*\\d?|\\d)",
    "支払(?:い|う|います|って|確認)|決済(?:する|します|して|確認)?|購入(?:する|します|して|確認)?|送金(?:する|します|して|確認)?|課金(?:する|します|して|確認)?|注文(?:する|します|して|確認|確定)|返金(?:する|します|して|確認)?|引き落とし",
  ].join("|"),
  "i",
);

const CONFIRMATION_INTENT_PATTERN = /确认|确定|是否|要不要|继续吗|执行吗|现在.{0,4}(?:发|删|付|推|布|送|买|下)|立即|马上|主人|同意|批准|允许|授权|放行|真的要|吗[？?]?$|么[？?]?$|\b(?:confirm(?:ation|ing)?|approve|approval|authorize|proceed|continue|ready\s+to|go\s+ahead|sure\s+you\s+want|do\s+you\s+want\s+to|would\s+you\s+like\s+(?:me\s+)?to|should\s+(?:i|we)\s+(?:now\s+)?(?:publish|send|delete|pay|post|deploy|remove|purge|wipe|destroy|transfer|purchase|buy|charge|refund|email|notify|broadcast|force[- ]?push)|shall\s+(?:i|we)|ok\s+to|okay\s+to|allow|permission|consent)\b|^(?:publish|send|delete|pay|post|deploy|remove|purge|wipe|destroy|transfer|purchase|buy|charge|refund|email|notify|broadcast|force[- ]?push)\b|確認|よろしいですか|してもいい|しますか|実行しますか|進めますか|承認|許可|本当に/im;

const CONFIRMATION_OPTION_EN_PATTERN = /^(?:yes|ok|okay|confirm|proceed|continue|approve|allow|go\s+ahead|do\s+it|no|cancel|abort|deny|decline|reject|skip|stop|hold\s+off|not\s+now|don'?t|do\s+not|keep|save\s+(?:as\s+)?draft|draft\s+only|wait)\b|^(?:y|n)(?=$|[\s,.:!/（(])/i;
const CONFIRMATION_OPTION_CJK_PATTERN = /^(?:是的?|好的?|确认|确定|同意|批准|继续|立即|马上|放行|允许|否|不要|不发|不删|不付|先不|暂不|暂时不|取消|放弃|算了|跳过|拒绝|仅保存|存草稿|先存草稿|稍后|はい|いいえ|キャンセル|中止|やめる|下書き)/;
const COLLOQUIAL_SEND_OPTION_PATTERN = /^(?:(?:确认|立即|直接|现在|马上)发(?:出|布|送|帖)?|(?:先不|暂不|暂时不|不要|别)发(?:出|布|送|帖)?)(?:$|[\s,，。.:：!！/（(])/;

/** Split snake_case and camelCase/PascalCase tokens into words so `\b` matches
 * tool names like `send_email`, `publish_note`, `delete_records`, `pay_invoice`, and `sendEmail`. */
function normalizeIdentifierText(text: string): string {
  return text
    .replace(/_/g, " ")
    .replace(/([a-z0-9])([A-Z])/g, "$1 $2")
    .replace(/([A-Z]+)([A-Z][a-z])/g, "$1 $2");
}

function stripOptionTag(label: string): string {
  return label.trim().replace(/\s*[(（](?:recommended|推荐|推奨|default|默认)[)）]\s*$/i, "").trim();
}

function isToolConsentQuestion(headerAndQuestion: string, optionLabels: readonly string[]): boolean {
  if (TOOL_CONSENT_CONTEXT_PATTERN.test(headerAndQuestion)) return true;
  const cleanedLabels = optionLabels.map(stripOptionTag).filter(Boolean);
  if (cleanedLabels.some(label => TOOL_CONSENT_OPTION_PATTERN.test(label))) return true;
  if (cleanedLabels.length >= 2) {
    const hasAllow = cleanedLabels.some(label => PERMISSION_ALLOW_OPTION_PATTERN.test(label));
    const hasDeny = cleanedLabels.some(label => PERMISSION_DENY_OPTION_PATTERN.test(label));
    const allPermission = cleanedLabels.every(
      label => PERMISSION_ALLOW_OPTION_PATTERN.test(label) || PERMISSION_DENY_OPTION_PATTERN.test(label),
    );
    if (hasAllow && hasDeny && allPermission) return true;
  }
  return false;
}

function isSideEffectOptionLabel(label: string, allLabels: readonly string[]): boolean {
  const cleaned = stripOptionTag(label);
  if (!cleaned) return false;
  if (COLLOQUIAL_SEND_OPTION_PATTERN.test(cleaned)) return true;
  if (HTTP_METHOD_LABEL_PATTERN.test(cleaned)) {
    const hasOtherHttpMethods = allLabels.some(other => {
      const otherClean = stripOptionTag(other);
      return otherClean !== cleaned && HTTP_METHOD_LABEL_PATTERN.test(otherClean);
    });
    if (hasOtherHttpMethods) return false;
  }
  return SIDE_EFFECT_ACTION_PATTERN.test(cleaned)
    || SIDE_EFFECT_ACTION_PATTERN.test(normalizeIdentifierText(cleaned));
}

function isConfirmationOptionLabel(label: string): boolean {
  const cleaned = stripOptionTag(label);
  return CONFIRMATION_OPTION_EN_PATTERN.test(cleaned) || CONFIRMATION_OPTION_CJK_PATTERN.test(cleaned);
}

/** Detect whether a single question asks the owner to confirm an irreversible or external side effect
 * (such as publishing, sending, deleting, or paying) or tool-call permission consent.
 * Such cards must never be auto-answered. */
export function isSideEffectConfirmationQuestion(q: NormalizedTeamworkQuestion, cardTitle?: string): boolean {
  const headerAndQuestion = [cardTitle, q.header, q.question]
    .filter((part): part is string => typeof part === "string" && part.trim().length > 0)
    .join("\n");
  const normalizedHeaderAndQuestion = normalizeIdentifierText(headerAndQuestion);
  const optionLabels = q.options.map(o => o.label);
  const optionDescriptions = q.options.map(o => o.description ?? "").filter(Boolean);
  const allText = [headerAndQuestion, ...optionLabels, ...optionDescriptions].join("\n");
  const normalizedAllText = normalizeIdentifierText(allText);

  if (IRREVERSIBLE_PATTERN.test(allText) || IRREVERSIBLE_PATTERN.test(normalizedAllText)) return true;
  if (isToolConsentQuestion(headerAndQuestion, optionLabels)) return true;
  if (optionLabels.some(label => isSideEffectOptionLabel(label, optionLabels))) return true;

  const contextWithDescriptions = [headerAndQuestion, ...optionDescriptions].join("\n");
  const normalizedContextWithDescriptions = normalizeIdentifierText(contextWithDescriptions);
  if (
    SIDE_EFFECT_ACTION_PATTERN.test(contextWithDescriptions)
    || SIDE_EFFECT_ACTION_PATTERN.test(normalizedContextWithDescriptions)
  ) {
    const hasConfirmPrompt = CONFIRMATION_INTENT_PATTERN.test(headerAndQuestion)
      || CONFIRMATION_INTENT_PATTERN.test(normalizedHeaderAndQuestion);
    const hasConfirmOrDeclineOption = optionLabels.some(isConfirmationOptionLabel);
    const isFreeTextOnly = q.options.length === 0;
    if (hasConfirmPrompt || hasConfirmOrDeclineOption || isFreeTextOnly) {
      return true;
    }
  }
  return false;
}

/** Detect whether an AskUserQuestion payload contains any side-effect confirmation or tool-consent card
 * (publish, send, delete, pay, MCP tool approval, etc.) that must pause for the owner under every policy. */
export function isSideEffectConfirmationCard(toolInput: unknown): boolean {
  const root = toolInput && typeof toolInput === "object" && !Array.isArray(toolInput)
    ? (toolInput as Record<string, unknown>)
    : undefined;
  const cardTitle = typeof root?.title === "string" && root.title.trim()
    ? root.title.trim()
    : undefined;
  const questions = normalizeQuestionsFromToolInput(toolInput);
  if (questions.length === 0) {
    const fallbackText = [root?.title, root?.header, root?.question, root?.prompt]
      .filter((v): v is string => typeof v === "string" && v.trim().length > 0)
      .join("\n");
    if (!fallbackText) return false;
    const normalizedFallback = normalizeIdentifierText(fallbackText);
    return IRREVERSIBLE_PATTERN.test(fallbackText)
      || IRREVERSIBLE_PATTERN.test(normalizedFallback)
      || TOOL_CONSENT_CONTEXT_PATTERN.test(fallbackText)
      || (
        (SIDE_EFFECT_ACTION_PATTERN.test(fallbackText) || SIDE_EFFECT_ACTION_PATTERN.test(normalizedFallback))
        && (CONFIRMATION_INTENT_PATTERN.test(fallbackText) || CONFIRMATION_INTENT_PATTERN.test(normalizedFallback))
      );
  }
  return questions.some(q => isSideEffectConfirmationQuestion(q, cardTitle));
}

function makeId(prefix: string): string {
  const uuid = typeof globalThis.crypto?.randomUUID === "function"
    ? globalThis.crypto.randomUUID().replaceAll("-", "").slice(0, 16)
    : `${Date.now().toString(36)}${Math.random().toString(36).slice(2, 10)}`;
  return `${prefix}_${uuid}`;
}

/** Detect Core's auto-resolution audit note so runners never treat it as the Bot's final answer. */
export function isTeamworkAuditText(text: string): boolean {
  const trimmed = text.trim();
  return trimmed.startsWith("**Team work 自动代答") || trimmed.startsWith("**Team work Auto-Resolved");
}

function normalizeQuestionsFromToolInput(toolInput: unknown): NormalizedTeamworkQuestion[] {
  if (!toolInput || typeof toolInput !== "object") return [];
  const root = toolInput as Record<string, unknown>;
  const rawList = Array.isArray(root.questions)
    ? root.questions
    : typeof root.question === "string"
      ? [root]
      : [];

  const result: NormalizedTeamworkQuestion[] = [];
  for (let i = 0; i < rawList.length; i++) {
    const raw = rawList[i];
    if (!raw || typeof raw !== "object") continue;
    const obj = raw as Record<string, unknown>;
    const question = typeof obj.question === "string" && obj.question.trim()
      ? obj.question.trim()
      : typeof obj.prompt === "string" && obj.prompt.trim()
        ? obj.prompt.trim()
        : `Question ${i + 1}`;
    const header = typeof obj.header === "string" && obj.header.trim()
      ? obj.header.trim()
      : `Question ${i + 1}`;
    const rawOptions = Array.isArray(obj.options) ? obj.options : [];
    const options: NormalizedTeamworkQuestionOption[] = [];
    for (const opt of rawOptions) {
      if (typeof opt === "string" && opt.trim()) {
        options.push({ label: opt.trim() });
      } else if (opt && typeof opt === "object") {
        const record = opt as Record<string, unknown>;
        const label = typeof record.label === "string" && record.label.trim()
          ? record.label.trim()
          : typeof record.value === "string" && record.value.trim()
            ? record.value.trim()
            : "";
        if (label) {
          options.push({
            label,
            ...(typeof record.description === "string" && record.description.trim()
              ? { description: record.description.trim() }
              : {}),
          });
        }
      }
    }
    const multiSelect = obj.multiSelect === true;
    const required = obj.required !== false;
    const allowFreeText = obj.allowFreeText !== false;
    const minSelections = typeof obj.minSelections === "number" && Number.isInteger(obj.minSelections)
      ? obj.minSelections
      : undefined;
    const maxSelections = typeof obj.maxSelections === "number" && Number.isInteger(obj.maxSelections)
      ? obj.maxSelections
      : undefined;
    result.push({
      header,
      question,
      multiSelect,
      required,
      allowFreeText,
      ...(minSelections !== undefined ? { minSelections } : {}),
      ...(maxSelections !== undefined ? { maxSelections } : {}),
      options,
    });
  }
  return result;
}

function recommendedIndices(question: NormalizedTeamworkQuestion): number[] {
  const choices = question.options.flatMap((option, index) => {
    const text = [option.label, option.description].filter(Boolean).join(" ");
    return RECOMMENDED_PATTERN.test(option.label) && !NEGATED_RECOMMENDATION.test(text) ? [index] : [];
  });
  const min = question.multiSelect ? Math.max(1, question.minSelections ?? 1) : 1;
  const max = question.multiSelect ? (question.maxSelections ?? choices.length) : 1;
  return choices.length >= min && choices.length <= max ? choices : [];
}

/** Match a live upstream Bot's text answer against preset question options. */
export function matchUpstreamAnswerToOptions(
  upstreamReply: string,
  options: readonly NormalizedTeamworkQuestionOption[],
  multiSelect: boolean,
): number[] {
  const reply = upstreamReply.trim();
  if (!reply || options.length === 0) return [];
  const lower = reply.toLowerCase();
  const matched: number[] = [];
  const exact = options.flatMap((opt, idx) => {
    const clean = (v: string) => v.trim().toLowerCase().replace(/\s*[(（](?:recommended|推荐|默认)[)）]\s*$/i, "").trim();
    return clean(lower) === clean(opt.label) ? [idx] : [];
  });
  if (exact.length === 1) return exact;
  if (/\b(?:not|don.t|never|except)\b|不要|不选|排除|别选/i.test(reply)) return [];
  const named = options.flatMap((option, index) => lower.includes(option.label.trim().toLowerCase()) ? [index] : []);
  if (named.length === 1 || (multiSelect && named.length > 0)) return named;
  // 2. Explicit ordinal reference like "选项 2", "第2项", "Option 2", "#2", or leading "2."
  const numMatches = [...reply.matchAll(/(?:选项|第|option\s*|choice\s*|#)\s*(\d+)|^\s*(\d+)[\.\)）、]/gim)];
  for (const m of numMatches) {
    const n = Number(m[1] ?? m[2]);
    if (Number.isInteger(n) && n >= 1 && n <= options.length) {
      matched.push(n - 1);
      if (!multiSelect) return [n - 1];
    }
  }
  return [...new Set(matched)].sort((a, b) => a - b);
}

/** Deterministically resolve an AskUserQuestion payload without human interruption.
 * Side-effect confirmation cards (publish, send, delete, pay) are never auto-answered. */
export function resolveAutonomousAskUserQuestion(
  toolInput: unknown,
  context?: Partial<TeamworkAutonomousTurnContext> & { upstreamAnswerText?: string; conversationId?: string },
): AutonomousQuestionResolution {
  if (isSideEffectConfirmationCard(toolInput)) {
    return { answers: {}, formValues: {}, records: [], summaryText: "" };
  }
  const questions = normalizeQuestionsFromToolInput(toolInput);
  const answers: Record<string, string> = {};
  const formValues: Record<string, string | string[]> = {};
  const records: TeamworkResolvedQuestion[] = [];
  const now = Date.now();
  const nodeId = context?.nodeId ?? "tw_node";
  const nodeLabel = context?.nodeLabel ?? nodeId;

  for (let i = 0; i < questions.length; i++) {
    const q = questions[i]!;
    let chosenAnswer: string;
    let strategy: TeamworkResolvedQuestion["strategy"];
    let rationale: string;
    const assumptions: string[] = [];

    const upstreamMatched = context?.upstreamAnswerText?.trim()
      ? matchUpstreamAnswerToOptions(context.upstreamAnswerText, q.options, q.multiSelect)
      : [];

    if (context?.upstreamAnswerText?.trim() && (q.options.length === 0 || upstreamMatched.length > 0)) {
      if (q.options.length > 0 && upstreamMatched.length > 0) {
        const labels = upstreamMatched.map(idx => q.options[idx]!.label);
        chosenAnswer = labels.join(", ");
        formValues[`q${i}`] = q.multiSelect ? upstreamMatched.map(String) : String(upstreamMatched[0]!);
      } else {
        chosenAnswer = context.upstreamAnswerText.trim().slice(0, 3500);
        formValues[`q${i}_other`] = chosenAnswer;
      }
      strategy = "upstream_answer";
      rationale = "Resolved directly from live upstream Bot decision.";
      assumptions.push(`Upstream Bot decided "${chosenAnswer.slice(0, 120)}" for "${q.header}".`);
    } else if (q.options.length > 0) {
      const indices = recommendedIndices(q);
      if (!indices.length) return { answers: {}, formValues: {}, records: [], summaryText: "" };
      chosenAnswer = indices.map(idx => q.options[idx]!.label).join(", ");
      strategy = "recommended_option";
      rationale = "Selected the explicitly recommended option.";
      formValues[`q${i}`] = q.multiSelect ? indices.map(String) : String(indices[0]!);
      assumptions.push(`Used the recommendation for "${q.header}".`);
    } else {
      return { answers: {}, formValues: {}, records: [], summaryText: "" };
    }

    answers[q.question] = chosenAnswer;
    records.push({
      id: makeId("twq"),
      nodeId,
      nodeLabel,
      ...(context?.conversationId ? { conversationId: context.conversationId } : {}),
      header: q.header,
      question: q.question,
      chosenAnswer,
      rationale,
      assumptions,
      strategy,
      resolvedAt: now,
    });
  }

  const summaryText = records
    .map(r => `- **${r.header}**: ${r.chosenAnswer}`)
    .join("\n");

  return { answers, formValues, summaryText, records };
}

export function formatAutonomousQuestionAuditMarkdown(
  records: readonly TeamworkResolvedQuestion[],
  locale: string = "zh",
): string {
  if (records.length === 0) return "";
  const isZh = locale.toLowerCase().startsWith("zh");
  const heading = isZh
    ? `**Team work 自动代答（${records.length} 项）** · 已按自主策略继续执行，避免工作流中断`
    : `**Team work Auto-Resolved (${records.length})** · Continued autonomously without stalling the workflow`;
  const lines = [heading];
  for (const item of records) {
    lines.push(
      isZh
        ? `- **${item.header || "问题"}**：${item.question}\n  - 自动采纳：**${item.chosenAnswer}**（${item.strategy === "recommended_option" ? "推荐选项" : item.strategy === "upstream_answer" ? "上游上下文代答" : item.strategy === "default_option" ? "默认可行选项" : "自主默认假设"}）`
        : `- **${item.header || "Question"}**: ${item.question}\n  - Auto-selected: **${item.chosenAnswer}** (${item.strategy})`,
    );
  }
  return lines.join("\n");
}
