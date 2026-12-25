// Hand-written inputs for protocol.ts: combinations that a schema's refinements
// look at, function calls and frame scripts. All data is made up.
import { createHash } from "node:crypto";
import { ZodError } from "zod";

import * as agentBus from "../../src/client-protocol/agent-bus.js";
import * as antigravity from "../../src/client-protocol/antigravity-presets.js";
import { attachmentMime } from "../../src/client-protocol/attachment-mime.js";
import { decodeBase64 } from "../../src/client-protocol/base64.js";
import { supportsBotMessageSteerEngine } from "../../src/client-protocol/bot-message-delivery.js";
import { isBotControl } from "../../src/client-protocol/bot-messages.js";
import { quotaReadingExpired } from "../../src/client-protocol/engine-quota.js";
import { stripSwarmTaskFields, stripTaskDetailFields } from "../../src/client-protocol/engine-tasks.js";
import { messageAttachmentIds } from "../../src/client-protocol/forwarding.js";
import { FRAGMENT_BYTES, FrameReader } from "../../src/client-protocol/fragments.js";
import { frameParts } from "../../src/client-protocol/fragments-node.js";
import { groupProjectAssignInstructions, groupRoomMemberIdentity } from "../../src/client-protocol/group-turn-guidance.js";
import { supportsGroupWorkspaces, workspaceLabels } from "../../src/client-protocol/group-workspaces.js";
import { blocksText } from "../../src/client-protocol/index.js";
import { CANVAS_TOOL_NAMES, isCanvasToolName, parseCanvasToolInput } from "../../src/client-protocol/infinite-canvas.js";
import { isolatedPayloadBytes } from "../../src/client-protocol/isolated-answer.js";
import { normalizedLink } from "../../src/client-protocol/links.js";
import { piSessionCommands } from "../../src/client-protocol/pi-commands.js";
import { reportFallback } from "../../src/client-protocol/report.js";
import * as run from "../../src/client-protocol/run.js";
import * as plan from "../../src/client-protocol/run-plan.js";
import { publicThinkingPreview } from "../../src/client-protocol/run-thinking.js";
import { runToolAction, runToolLabels } from "../../src/client-protocol/run-tools.js";
import { normalizeCodexServiceTier, normalizeOmpServiceTier, supportsNativeSpeedEngine } from "../../src/client-protocol/speed.js";
import { isTerminalSwarmMemberState, swarmMemberStatusCopy } from "../../src/client-protocol/swarm-member-status.js";
import * as teamwork from "../../src/client-protocol/teamwork-question.js";
import { isGeneratedVoiceFilename } from "../../src/client-protocol/voice-presentation.js";
import { readReport, readWidget, widgetBlock } from "../../src/client-protocol/widget.js";
import * as workbench from "../../src/client-protocol/workbench.js";
import * as design from "../../src/client-protocol/workbench-design.js";
import { isTaroCubCoreSlashCommand } from "../../src/core/slash-command-registry.js";
import * as approval from "../../src/state/approval-mode.js";
import { ConfigFileSchema, formatSchemaError } from "../../src/state/config-file-schema.js";
import * as permission from "../../src/state/permission-options.js";

/** `base` with each group of changes; `undefined` removes a key. */
const vary = (base: Record<string, unknown>, ...changes: Record<string, unknown>[]) =>
  [base, ...changes.map(change => JSON.parse(JSON.stringify({ ...base, ...change })))];
const object = (count: number, value: unknown, name = (index: number) => `k${index}`) =>
  Object.fromEntries(Array.from({ length: count }, (_, index) => [name(index), value]));

const engines = ["codex", "claude", "kimi", "deepseek", "antigravity", "pi", "omp", "opencode", "custom-acp"] as const;
const bot = { requestId: "r1", name: "Bot", engine: "codex", model: "" };
const report = { version: 1, columns: ["Day", "Count", "Rate"], rows: [["Mon", 1, 2.5], ["Tue", null, -3]] };
const chart = { kind: "bar", category: 0, values: [1] };
const historySource = { conversationId: "c1", messageId: "m1" };
const links = [
  "https://example.com", "http://example.com:80/a b", "https://example.com:443/%7Ea?q=é#ü", "HTTPS://EXAMPLE.COM/A/../b/./c", "https://user@example.com", "https://user:pw@example.com",
  "https://@example.com", "https://例え.テスト/道", "https://xn--r8jz45g.xn--zckzah/", "https://faß.example", "https://EXAMPLE。com/", "http://127.1", "http://0x7f.1/", "http://256.1.1.1", "http://10.2.3", "http://[::1]:8080/", "http://[::FFFF:10.2.3.4]",
  "http://[zz]", "ftp://example.com", "javascript:alert(1)", "file:///tmp/a", "example.com", "//example.com", "https:example.com", "https:/example.com/a", "https:\\\\example.com\\a", " https://example.com ", "https://exa mple.com",
  "https://exa\tmple.com\n/a", "https://example.com:99999", "https://example.com:", "https://example.com:0080", "https://", "https://?a", "https://a..b/", "https://-a.example/", "https://a_b.example/", "https://example.com./", "https://ex%41mple.com/%zz?%zz'\"<>`{}|^#`<\"", "https://example.com/😀?😀#😀", "", "https://a%00b.example", "http:///example.com/x", "https://example.com/a;b=c?d=e&f=g;h", "https://a.example?x", "https://a.example#x", "https://%F0%9F%98%80.example/",
];

/** More inputs for a schema, by its Rust name. */
export const extra: Record<string, any[]> = {
  link_url_schema: [...links, `https://example.com/${"a".repeat(2028)}`, `https://example.com/${"a".repeat(2029)}`, `https://example.com/${"é".repeat(400)}`],
  create_bot_schema: [
    ...vary(bot, ...["claude", "antigravity", "kimi", "deepseek", "pi", "omp", "opencode", "custom-acp"].map(engine => ({ engine }))),
    ...["codex", "claude", "pi", "omp", "opencode", "deepseek"].flatMap(engine => vary({ ...bot, engine }, { model: "m".repeat(128) }, { model: "m".repeat(129) }, { model: "m".repeat(512) }, { model: "provider/model-1" }, { model: "a b" }).slice(1)),
    ...["codex", "claude", "deepseek", "custom-acp"].flatMap(engine => vary({ ...bot, engine },
      { customAgentId: "agent-1" }, { deepseekConfigSource: "web" }, { deepseekConfigSource: "client" }, { deepseekConfigSource: "cli" }, { effort: "high" }, { effort: "max" }, { role: "dispatcher" }, { role: "regular" },
      { role: "dispatcher", dispatcher: { allowedEngines: ["codex"], mode: "ask", maxConcurrent: 1, nodes: [] } }, { dispatcher: { allowedEngines: ["codex"], mode: "ask", maxConcurrent: 1, nodes: [] } },
      { name: "  " }, { name: " Bot " }, { name: "/x" }, { avatar: "a1" }, { workspacePath: "/tmp/web" }, { workspace: "/tmp/web" }, { workspace: " " }).slice(1)),
  ],
  report_schema: [
    ...vary(report, { chart }, { timeline: { date: 0, title: 1 } }, { chart, timeline: { date: 0, title: 1 } }, { chart: { ...chart, values: [0] } }, { chart: { ...chart, values: [1, 1] } }, { chart: { ...chart, values: [1, 2] } },
      { chart: { ...chart, values: [3] } }, { chart: { ...chart, category: 3 } }, { chart: { ...chart, category: 1, values: [0] } }, { timeline: { date: 0, title: 1, detail: 3 } }, { timeline: { date: 0, title: 1, detail: 2 } },
      { metrics: [{ label: "Sum", column: 1, operation: "sum" }] }, { metrics: [{ label: "Sum", column: 0, operation: "sum" }] }, { metrics: [{ label: "n", column: 0, operation: "count" }] }, { metrics: [{ label: "n", column: 3, operation: "count" }] },
      { rows: [["Mon", 1]] }, { rows: [["Mon", 1, 2, 3]] }, { rows: [] }, { chart, rows: Array.from({ length: 60 }, (_, index) => [`d${index}`, index, 1]) }, { chart, rows: Array.from({ length: 61 }, (_, index) => [`d${index}`, index, 1]) },
      { chart, rows: [["Mon", "1", 2]] }, { chart: { ...chart, values: [1, 0] }, rows: [["Mon", 1]] }, { rows: Array.from({ length: 200 }, () => ["x".repeat(330), 1, 2]) }, { rows: Array.from({ length: 200 }, () => ["é".repeat(160), 1, 2]) }, { rows: Array.from({ length: 200 }, () => ["x".repeat(280), 1, 2]) }),
    { ...report, title: "x" }, { ...report, rows: [[true, 1, 2]] }, { ...report, rows: [["a".repeat(501), 1, 2]] }, { ...report, rows: [["a", 1e12, -1e12]] }, { ...report, rows: [["a", 1e12 + 1, 0]] },
  ],
  widget_input_schema: [
    { title: " T ", summary: " S ", html: " <p>x</p> " }, { title: "T", summary: "S", report }, { title: "T", summary: "S" }, { title: "T", summary: "S", html: "x", report }, { title: "T", summary: "S", report: { ...report, rows: [["a"]] } },
    { title: "T", summary: "S", html: "a".repeat(128 * 1024) }, { title: "T", summary: "S", html: "a".repeat(128 * 1024 + 1) }, { title: "T", summary: "S", html: "é".repeat(64 * 1024 + 1) },
  ],
  group_stance_schema: ["propose", "agree", "disagree", "abstain"].flatMap(stance => [{ stance }, { stance, proposal: "Do it" }, { stance, proposalId: "P1" }, { stance, proposalId: "P1", proposal: "Do it", summary: " s " }, { stance, proposal: "  " }, { stance, proposalId: "P1234" }, { stance, proposalId: "p1" }]),
  history_native_anchor_schema: [object(3, "v"), { kind: "codex", threadId: "t1" }, { anchor: "a".repeat(5000) }, object(80, "v")],
  history_context_schema: vary({ source: historySource }, { boundary: "after" }, { boundary: { messageId: "m1" } }),
  history_action_schema: [
    { kind: "fork" }, { kind: "fork", scope: "whole" }, { kind: "fork", scope: "message" }, { kind: "fork", scope: "message", messageId: "m1" }, { kind: "fork", scope: "whole", messageId: "m1" }, { kind: "fork", scope: "whole", title: " " },
    { kind: "rewind" }, { kind: "rewind", messageId: "m1" }, { kind: "edit", messageId: "m1", text: "x" }, { kind: "restore" }, { kind: "other" },
  ],
  design_path: ["project/a.html", "project/é/名 1.css", "project/a b.js", "project/a ", "project/ a", "project//a", "project/.a", "project/a/../b", "project/constructor", "project/prototype/a", "project/a+b-(1).txt", "project", "other/a", "project/a\n", "project/_a", "project/-a", "project/a\u0301", "project/\u0301a"],
  design_read_schema: [{}, { path: "project/a" }, { path: "project/a", revision: 1 }, { afterPath: "project/a" }, { afterPath: "project/a", revision: 1 }, { revision: 0 }, { path: "project/a", afterPath: "project/a", revision: 1 }, { path: "project/a", offset: 1, limit: 32_000 }],
  design_history_list_schema: [{}, { version: 1 }, { afterPath: "project/a" }, { revision: 1 }, { version: 1, afterPath: "project/a" }, { version: 1, afterPath: "project/a", revision: 0 }, { version: 1, before: 2 }, { before: 2, limit: 50 }, { version: 1, revision: 3 }],
  design_publish_schema: [{ files: {} }, { files: { "project/a": null } }, ...[64, 65].map(count => ({ files: object(count, null, index => `project/f${index}`) })), { files: { "a": null } }, { files: { "project/a": { content: "é".repeat(64 * 1024) } } }, { files: { "project/a": { content: "é".repeat(64 * 1024 + 1) } } }],
  markdown_patch_schema: [{ edits: [{ oldText: "", newText: "a" }] }, { edits: [{ oldText: "a", newText: "" }] }, { edits: [] }],
  workbench_request_schema: [
    { requestId: "r1", operation: "tabs.list", payload: { deep: [{ a: [1, "x", null, true] }] } }, { requestId: "r1", operation: "tabs.list", payload: "text" }, { requestId: "r1", operation: "tabs.list", payload: { text: "a".repeat(600 * 1024) } }, { requestId: "r1", operation: "nope" },
  ],
  workbench_receipt_schema: ["success", "applied", "failed"].flatMap(status => [{ requestId: "r1", status, target: { deviceId: "d1", windowId: "w1" } }, { requestId: "r1", status, saved: true, target: { deviceId: "d1", windowId: "w1" } }, { requestId: "r1", status, saved: false, target: { deviceId: "d1", windowId: "w1" } }]),
  pi_session_ui_schema: [
    { status: object(20, "x"), widgets: {} }, { status: object(21, "x"), widgets: {} }, { status: {}, widgets: object(10, { lines: ["x"], placement: "aboveEditor" }) }, { status: {}, widgets: object(11, { lines: ["x"], placement: "aboveEditor" }) },
  ],
  agent_bus_instruction_schema: ["\u200b", "\u200b\u00ad ", "a\u200b", "\u3164", "名", "\n\t", " a "],
  message_schema: [{ id: "m1", conversationId: "c1", authorId: "u1", authorType: "user", blocks: [{ type: "text", text: "x" }], createdAt: 1, updatedAt: 1, status: "complete", version: 1 }],
  id_schema: ["a".repeat(128), "a".repeat(129), "a.b", "a/b", "é"],
  config_file_schema: [{}, { engine: "codex", unknown: { nested: true } }, { engine: "custom-acp" }, { engine: "custom-acp", customAgentId: "a1" }, { engine: "codex", customAgentId: "a1" }, { approvalMode: "auto" }, { budgetUsd: 0 }, { budgetUsd: -1 }, { verbosity: 3 }, { locale: "" }, []],
  schedule_timing_schema: [{ kind: "cron", expression: "0 9 * * *" }, { kind: "cron", expression: "0 9 * *", timezone: "Asia/Tokyo" }, { kind: "every", minutes: 5 }, { kind: "at", at: "2026-12-25T01:02:03Z" }],
};

type Call = [string, unknown[], { ok?: unknown } | { error: string }];
const list: Call[] = [];
const plain = (value: unknown) => value === undefined ? undefined : JSON.parse(JSON.stringify(value));
const missing = { "×": [] };
/** Records `name(...args)`; a missing `ok` is `undefined`, validation errors are `path:code` lists. */
function record(name: string, original: (...args: any[]) => unknown, ...argLists: unknown[][]) {
  for (const args of argLists) {
    const before = args.map(value => value === undefined ? missing : plain(value));
    let outcome: Call[2];
    try { outcome = { ok: plain(original(...args)) }; } catch (error) { outcome = { error: error instanceof ZodError ? error.issues.map(issue => `${issue.path.join(".")}:${issue.code}`).join(" ") : (error as Error).message }; }
    list.push([name, before, outcome]);
  }
}

const summary = { version: 1, id: "run1", phase: "working", startedAt: 10, updatedAt: 20, revision: 5, count: 1, completed: 0, failed: 0, truncated: false };
const phases = ["thinking", "working", "answering", "waiting_approval", "waiting_answer", "stopping", "delivering", "done", "partial", "error", "stopped", "interrupted"];
const entry = (more: Record<string, unknown>) => ({ seq: 1, revision: 1, kind: "plan", status: "done", at: 1, ...more });
const todos = (...items: [string, string?][]) => JSON.stringify({ todos: items.map(([content, status]) => ({ content, status })) });
const option = (label: string, description?: string) => ({ label, ...(description ? { description } : {}) });
const question = (more: Record<string, unknown> = {}) => ({ questions: [{ header: "Layout", question: "Which layout?", options: [option("Grid (recommended)"), option("List")], ...more }] });

function questionCalls() {
  const labels = [
    "允许本次", "本会话允许 (推荐)", "Allow once", "allow for this session", "Always allow", "今回のみ許可", "Allow", "Deny", "批准", "拒绝", "許可する", "キャンセル", "Cancel", "我确认", "我本人确认。", "I personally confirm!", "push to demo/repo", "Force-push to demo/repo/main",
    "确认发布", "立即推送 (推荐)", "确认方案", "Yes, make it public", "yes and send", "Send now", "Send weekly", "Pay $20", "pay later", "はい、公開", "今すぐデプロイ", "Go ahead, merge", "OK - ship", "confirm the plan", "deploy it permanently", "发布页", "Publish page",
    "Grid (recommended)", "Grid（推荐）", "网格 (推奨)", "Grid (default)", "Not recommended (recommended)", "不推荐 (推荐)", "generally not the recommended (recommended)", "irreversible step", "无法撤销", "取り消せません", "it can't be undone",
  ];
  const titles = ["[本人确认]", "［ 本人确认 ］", "【本人确认】x", "[本人 确认]", "MCP 服务: demo", "MCP server：demo", "Permission request", "tool call consent", "持续授权", "codex_approval_kind", "Destructive action", "Publish the page?", "删除哪一项?"];
  const cards: unknown[] = [
    ...labels.map(label => question({ options: [option(label), option("List")] })), ...labels.map(label => question({ options: [option(label), option("Cancel")] })),
    question({ options: [option("Allow"), option("Deny"), option("Other")] }), question({ options: [option("Approve (recommended)"), option("Reject")] }), question({ options: [option("push to demo/repo")] }),
    ...titles.flatMap(title => [{ title, ...question() }, question({ header: title }), question({ question: title }), { title }, { prompt: title }]),
    question({ options: [option("Grid", "This is irreversible"), option("List")] }), question({ options: ["Grid (recommended)", " ", 7, { value: "v" }, { label: " ", value: " w " }, {}, null, ["x"]] }),
    question({ header: " ", question: "", prompt: " Pick " }), question({ header: 1, question: 2 }), { question: "Q?", options: ["A (recommended)", "B"] }, { question: "Q?" }, { questions: [] }, { questions: [null, 3, [], { question: "Q" }] }, {}, null, "x", [], [question()],
    question({ multiSelect: true, options: ["A (recommended)", "B (recommended)", "C"] }), question({ multiSelect: true, maxSelections: 1, options: ["A (recommended)", "B (recommended)"] }), question({ multiSelect: true, minSelections: 2, options: ["A (recommended)", "B"] }),
    question({ multiSelect: true, minSelections: 1.5, maxSelections: 2, options: ["A (recommended)", "B (recommended)"] }), question({ options: ["A (recommended)", "B (recommended)"] }), question({ options: [] }), question({ required: false, allowFreeText: false }),
    { questions: [question().questions[0], question({ question: "Second?", options: ["X", "Y (推荐)"] }).questions[0]] }, { questions: [question().questions[0], { question: "No options" }] }, question({ options: [option("Grid (recommended)", "not recommended for phones"), option("List")] }),
    question({ header: "H".repeat(300), question: "名".repeat(300) }),
  ];
  const contexts = [{}, { runId: "run1", nodeId: "n1", nodeLabel: "Draft", conversationId: "c1" }, { nodeId: "n1", upstreamAnswerText: "List" }, { nodeId: "n1", upstreamAnswerText: " 选项 2 " }, { upstreamAnswerText: "free text 名".repeat(500) }, { upstreamAnswerText: " " }];
  const resolve = (input: unknown, context: any) => {
    const found = teamwork.resolveAutonomousAskUserQuestion(input, context);
    return { answers: found.answers, formValues: found.formValues, summaryText: found.summaryText, records: found.records.map(({ id, resolvedAt, ...rest }) => { if (!/^twq_[0-9a-f]{16}$/.test(id) || !(resolvedAt > 0)) throw new Error("unexpected record"); return rest; }) };
  };
  record("is_side_effect_confirmation_card", teamwork.isSideEffectConfirmationCard, ...cards.map(card => [card]));
  record("resolve_autonomous_ask_user_question", resolve, ...cards.map(card => [card, contexts[1]]), ...cards.slice(-24).map(card => [card, contexts[2]]), ...[question(), question({ multiSelect: true }), question({ options: [] }), { questions: [{ question: "A?" }, { question: "B?" }] }].flatMap(card => contexts.slice(2).map(context => [card, context])));
  record("has_teamwork_owner_confirmation_marker", teamwork.hasTeamworkOwnerConfirmationMarker, ...titles.map(title => [title]), ["see [本人确认] here"], ["本人确认"], [""]);
  const choices = [option("Grid (recommended)"), option("List view"), option("网格"), option("列表 (推荐)"), option("Do not use grid")];
  const replies = ["Grid", "grid (recommended)", "GRID (默认)", "list view", "I pick List view.", "Grid and List view", "not List view", "不要网格", "don't use List view", "option 2", "Option 2 and #3", "选项 4", "第3项", "2. because", "2) x\n3) y", "#0", "#9", "choice 1", "", "  ", "nothing", "网格或列表", "列表", "第 2 和 第 1", "option 99999999999999999999", "2、好", "İ grid"];
  record("match_upstream_answer_to_options", teamwork.matchUpstreamAnswerToOptions as any, ...replies.flatMap(reply => [[reply, choices, false], [reply, choices, true]]), ["x", [], false]);
  const audit = [["recommended_option", "Layout"], ["upstream_answer", ""], ["default_option", "名"], ["contextual_synthesis", "H"]].map(([strategy, header]) => ({ id: "twq_1", nodeId: "n1", nodeLabel: "N", header, question: "Q?", chosenAnswer: "A", rationale: "r", assumptions: [], strategy, resolvedAt: 1 }));
  record("format_autonomous_question_audit_markdown", teamwork.formatAutonomousQuestionAuditMarkdown as any, [[], "zh"], [audit, "zh"], [audit, "zh-CN"], [audit, "en"], [audit, "ja"]);
}

function runCalls() {
  const inputs = [
    undefined, "", "{", "[]", "null", "{}", JSON.stringify({ todos: {} }), todos(), todos(["A", "completed"], ["B", "DONE"], ["C", "Running"], ["D", "inProgress"], ["E", "in_progress"], ["F"], ["G", "x"]), todos(["  A  "], ["  "]),
    JSON.stringify({ entries: [{ text: "A" }, { content: 1, text: " B " }, null, "x", [], { content: "", text: "C" }] }), JSON.stringify({ plan: [{ content: "A" }] }), JSON.stringify({ todos: null, plan: [{ content: "A" }] }),
    todos(["x".repeat(321), "completed"]), todos(...Array.from({ length: 51 }, (_, index) => [`t${index}`, index < 3 ? "done" : "pending"] as [string, string])),
    ...[{ total: 9 }, { total: 9, completed: 4 }, { total: 9, completed: 0 }, { total: 9, completed: 10 }, { total: 1, completed: 1 }, { total: 2, completed: 2 }, { total: 9.5 }, { total: "9" }, { truncated: true }, { truncated: "true" }, { total: 3, truncated: true }, { total: 2, truncated: true }].map(more => JSON.stringify({ todos: [{ content: "A", status: "done" }, { content: "B" }], ...more })),
  ];
  record("parse_run_plan", plan.parseRunPlan as any, ...inputs.map(input => [input]));
  const big = (count: number, size: number) => ({ todos: Array.from({ length: count }, (_, index) => ({ content: `${index} ${"名x".repeat(size)}`, status: "completed", note: "n".repeat(50) })) });
  record("serialize_run_plan_input", plan.serializeRunPlanInput as any, ...[undefined, null, "x", [1], { a: 1 }, big(2, 3)].map(value => [value, 32768]),
    ...[10, 60, 200, 260, 400, 1000, 4000].flatMap(limit => [[big(4, 5), limit], [{ ...big(3, 30), total: 80, completed: 9 }, limit], [{ ...big(3, 30), truncated: true }, limit]]), ...[1000, 5000].map(limit => [big(60, 20), limit]), [{ note: "n".repeat(100) }, 50], [["n".repeat(100)], 50], [{ todos: [{ content: " " }], note: "n".repeat(100) }, 50]);
  const entries: unknown[][] = [
    [], [entry({ input: todos(["A"]) })], [entry({ input: todos(["A"]) }), entry({ seq: 2, revision: 2, input: todos(["B"]) })], [entry({ seq: 3, revision: 2, input: todos(["A"]) }), entry({ seq: 2, revision: 2, input: todos(["B"]) })],
    [entry({ input: todos(["A"]) }), entry({ seq: 2, revision: 2, name: "native-todo", input: todos() })], [entry({ input: todos(["A"]) }), entry({ seq: 2, revision: 2, input: todos() })], [entry({ input: todos(["A"]), status: "error" })], [entry({ input: todos(["A"]), revision: 6 })],
    [entry({ input: todos(["A"]), scope: { id: "s1", kind: "subagent" } })], [entry({ input: todos(["A"]), kind: "tool" })], [entry({ input: todos(...Array.from({ length: 60 }, (_, index) => [`t${index}`, "done"] as [string, string])) })], [entry({ input: JSON.stringify({ todos: [{ content: "A" }], truncated: true }) })], [entry({ input: JSON.stringify({ todos: [{ content: "A" }], total: 4, completed: 2 }) })], [entry({ name: "native-todo", input: todos() })],
  ];
  record("public_plan_preview", plan.publicPlanPreview as any, ...entries.map(items => [items, summary]));
  const thought = (text: string, more = {}) => entry({ kind: "thinking", text, ...more });
  record("public_thinking_preview", publicThinkingPreview as any, ...[[], [thought(" A ")], [thought("A"), thought("  ", { seq: 2 })], [thought("A"), thought("B", { seq: 2, scope: { id: "s1", kind: "subagent" } })], [thought("A"), thought("B", { seq: 2, revision: 6 })], [thought("x".repeat(601))], [thought(`${"x".repeat(9)}${"名".repeat(600)}`)], [thought(`a😀${"x".repeat(599)}`)], [thought(`a😀${"x".repeat(598)}`)], [thought("A"), entry({ kind: "text", text: "B" })]].map(items => [items, summary]),
    ...phases.map(phase => [[thought("A")], { ...summary, phase }]));
  const card = (extra: unknown, more = {}) => ({ type: "card", elements: [], extra, ...more });
  const done = { ...summary, phase: "done" };
  record("native_run", run.nativeRun, ...[card({ nativeRun: summary }), card({ nativeRun: { ...summary, extra: 1 } }), card({ scopedRun: summary }), card({}), { type: "card", elements: [] }].map(block => [block]));
  record("any_run", run.anyRun, ...[card({ nativeRun: summary }), card({ scopedRun: summary }), card({ nativeRun: { ...summary, id: "" }, scopedRun: summary }), card({ nativeRun: summary, scopedRun: done }), card({ scopedRun: 1 })].map(block => [block]));
  record("scoped_journal", run.scopedJournal as any, ...[{ runId: "run1", revision: 5, pending: true }, { runId: "run2", revision: 5, pending: true }, { runId: "run1", revision: 4, pending: true }, { runId: "run1", revision: 5 }, undefined].map(scopedJournal => [card({ scopedJournal }), summary]));
  record("is_run_active", run.isRunActive as any, ...phases.map(phase => [phase]));
  record("is_context_maintenance", (kind, name) => run.isContextMaintenance({ kind, name }), ["text", "context_compaction"], ["text", "context_checkpoint"], ["text", "x"], ["text", undefined], ["tool", "context_compaction"]);
  const marker = { messageId: "m1", runId: "run1", revision: 5, contentSeq: 1, contentAt: 2 };
  const message = (more: Record<string, unknown> = {}, extraMore: Record<string, unknown> = {}) => ({ id: "m1", authorType: "bot", status: "complete", blocks: [card({ nativeRun: done, nativeRunPlanActivity: marker, ...extraMore })], ...more });
  record("run_plan_activity", plan.runPlanActivity as any, ...[message(), message({ id: "m2" }), message({ authorType: "user" }), message({ status: "streaming" }), message({ blocks: [] }), message({ blocks: [{ type: "text", text: "x" }] }), message({}, { scopedRun: done }), message({}, { nativeRun: summary }), message({}, { nativeRunPlanActivity: { ...marker, revision: 4 } }), message({}, { nativeRunPlanActivity: { ...marker, runId: "x" } }), message({}, { nativeRunPlanActivity: { ...marker, zz: 1 } })].map(value => [value]));

  const tools = ["", "Agent", "Task", "mcp__x__Task", "CodexAgent", "subagent", "wait_agent", "send_message", "interrupt_agent", "list_agents", "str_replace_editor", "x.str_replace_editor", "TodoWrite", "SetTodoList", "update_plan", "Read", "read_file", "view-file", "ViewFileOutline", "mcp__fs__list_dir", "Write", "write_to_file", "Edit", "multi_replace_file_content", "apply_patch", "fileChange", "WebSearch", "web_fetch", "WebExtract", "browse", "tool:grep", "Glob", "find_by_name", "Bash", "shell", "exec_command", "a/commandExecution", "Terminal", "command_status", "other", "名", "İread"];
  record("run_tool_action", runToolAction as any, ...tools.map(name => [name]), ["str_replace_editor", { command: "view" }], ["str_replace_editor", { command: "create" }], ["Read", { command: "x" }]);
  record("run_tool_labels", runToolLabels as any,
    ...["file_path", "path", "file", "filename", "filePath", "TargetFile", "AbsolutePath", "DirectoryPath", "SearchPath", "query", "q", "Query", "SearchTerm", "pattern", "Pattern", "description", "Description", "action", "zz"].map(key => [{ [key]: " v " }, "x"]),
    [{ file_path: " ", path: "/tmp/a", query: 1, q: "b", description: "" }, undefined], [{ command: "view", path: "/tmp/a" }, "str_replace_editor"], [{ command: "other" }, "str_replace_editor"], [{ command: "insert" }, "a.b:str_replace_editor"], [{ command: "insert" }, "x"], [{ action: "spawn" }, "CodexAgent"], [{ action: "spawn", description: "d", file: "f", pattern: "p" }, "CodexAgent"], [{}, "x"]);
}

function stateCalls() {
  const modes = ["normal", "full-auto", "bypass", "other", undefined, 1];
  record("resolve_approval_mode", approval.resolveApprovalMode, ...modes.map(mode => [mode]));
  record("normalize_approval_mode", approval.normalizeApprovalMode, ...modes.map(mode => [mode]));
  record("resolve_approval_mode_for_engine", approval.resolveApprovalModeForEngine, ...engines.flatMap(engine => modes.flatMap(mode => [[engine, mode, false], [engine, mode, true]])));
  record("render_approval_mode_status", approval.renderApprovalModeStatus as any, ...engines.flatMap(engine => modes.slice(0, 5).flatMap(mode => ["zh", "en", "ja"].map(locale => [engine, mode, locale, locale !== "en"]))));
  record("render_antigravity_legacy_command_unavailable", approval.renderAntigravityLegacyCommandUnavailable as any, ["zh", "/compact"], ["en", "/swarm"], ["ja", "/compact"]);
  record("permission_options", permission.permissionOptions as any, ...engines.flatMap(engine => [undefined, "process", "app-server", "print", "acp"].map(runtime => [engine, runtime])));
  record("default_permission", permission.defaultPermission as any, ...engines.map(engine => [engine]));
  const configs = [{}, { approvalMode: "normal" }, { approvalMode: "full-auto" }, { approvalMode: "bypass" }, { approvalMode: "bypass", kimiAutoNeverAskAcknowledged: true }, { approvalMode: "normal", claudePermissionMode: "auto" }, { approvalMode: "normal", claudePermissionMode: "acceptEdits" }, { approvalMode: "normal", claudePermissionMode: "manual" }, { claudePermissionMode: "auto" }];
  record("current_permission", permission.currentPermission as any, ...engines.flatMap(engine => configs.map(config => [engine, config])));
  record("permission_runtime", permission.permissionRuntime as any, ...["codex", "antigravity"].flatMap(engine => [{}, { codexRuntime: "process", antigravityRuntime: "acp" }, { antigravityRuntime: "acp", antigravityAcpLegacyTurnApproval: true }, { antigravityAcpLegacyTurnApproval: "true" }].map(config => [engine, config])));
  record("apply_permission", (config, engine, choice) => { permission.applyPermission(config, engine, choice); return config; },
    ...engines.flatMap(engine => permission.PERMISSION_CHOICES.map(choice => [{ model: "m", claudePermissionMode: "auto", kimiAutoNeverAskAcknowledged: true, approvalMode: "normal", z: 1 }, engine, choice])), [{}, "claude", "claude-auto"]);
  record("is_taro_cub_core_slash_command", isTaroCubCoreSlashCommand, ...["/help", " /HELP x", "/help@bot_1", "/help@", "/helpx", "help", "/", "/unknown", "/model\n", "/model:x", "/new session", undefined, "/stop@Bot.name-1 now", "//help"].map(text => [text]));
  record("format_schema_error", (input: unknown) => { const found = ConfigFileSchema.safeParse(input); return found.success ? undefined : formatSchemaError(found.error); }, [{}], [[]], [{ engine: 1 }], [{ engine: "x" }], [{ verbosity: 9 }], [{ budgetUsd: "1", engine: 2 }]);
}

function blockCalls() {
  const element = { type: "column", text: "T", options: [{ label: "A", value: "a" }, { label: "B", value: "b" }], attachmentId: "f1", children: [{ type: "markdown", text: "C", attachmentId: "f2" }, { type: "markdown" }] };
  const blocks = [
    { type: "text", text: "Hello" }, { type: "text", text: "" }, { type: "card", title: "Card", elements: [element, { type: "markdown", text: "" }] }, { type: "card", elements: [element], extra: { promptQueue: { id: "q1" } } }, { type: "steering", status: "queued" },
    { type: "file", attachmentId: "f3", name: "a.txt" }, { type: "image", attachmentId: "f1", title: "Pic" }, { type: "image", attachmentId: "f4" }, { type: "image", attachmentId: "f5", title: "" }, { type: "audio", attachmentId: "f6", name: "voice.ogg" },
  ];
  record("blocks_text", blocksText as any, [blocks], [[]], ...blocks.map(block => [[block]]));
  record("message_attachment_ids", value => [...messageAttachmentIds(value)], [blocks], [[]], [[{ type: "file", attachmentId: "" }, { type: "card", elements: [{ type: "image", attachmentId: "" }] }]]);
  record("attachment_mime", attachmentMime, ...["a.png", "a.JPG", "a.jpeg", "dir.png/a", "dir\\b.pdf", ".png", "a.", "a", "", "a.tar.gz", "a.md", "a.ts", "a.toString", "a.webp", "a.m4a", "a.mp3", "a.docx", "a.xlsx", "a.svg", "a.html", "a.json", "a.csv", "a.zip", "a.mp4", "a.名"].map(name => [name]));
  record("decode_base64", value => [...decodeBase64(value)], ...["", "QQ==", "QUI=", "QUJD", "QQ", "QUI", "Q", "QQ=", "Q===", "Q Q = =", "QUJD\nRA==", "QR==", "+/+/", "-_-_", "QQ==QQ==", "é", "QUJDRA", "=", "===="].map(value => [value]));
  record("normalized_link", normalizedLink, ...links.map(link => [link]), ["http://user:@example.com"], ["http://:@example.com"]);
  record("is_bot_control", isBotControl, ...["/new", " /new x", "/new@bot x", "/New", "/1", "/a.b-c", "new", "/new/x", "/new,x", "/", "/ſ", "/\u212a", "\u3000/new"].map(text => [text]));
  record("has_visible_agent_bus_text", agentBus.hasVisibleAgentBusText, ...["", " ", "a", "\u200b", "\u200d\ufe0f", "\u3164", "\u115f", "\u{e0100}", "😀", "\u00ad", "\u2800", "\ufeff", "\u061c", "\u180e", "\u{1d173}"].map(text => [text]));
  record("is_generated_voice_filename", isGeneratedVoiceFilename, ...["voice-1234567890.m4a", "VOICE-12345678901.OGG", "voice-123.m4a", "voice-1234567890.mp3", "voice-1234567890.wav\n", "xvoice-1234567890.wav"].map(name => [name]));
  const reportBlock = (value: unknown) => ({ type: "card", elements: [], extra: { report: value } });
  record("report_fallback", reportFallback as any, [report], [{ ...report, columns: ["<b>&\"'"], rows: Array.from({ length: 14 }, (_, index) => [index % 2 ? `${"名".repeat(79)}<x` : index / 3]), source: "S<", note: "N&" }], [{ ...report, columns: ["a"], rows: [[`${"x".repeat(80)}`], [`${"x".repeat(81)}`], [null], [""]], source: "", note: "" }]);
  record("widget_block", widgetBlock as any, [{ title: " T ", summary: " S ", html: " <p>x</p> " }], [{ title: "T", summary: "S", report: { ...report, columns: [" Day ", "Count", "Rate"] } }], [{ title: "", summary: "S", html: "x" }], [{ title: "T", summary: "S" }], [{ title: "T", summary: "S", report: { ...report, rows: [["a"]] } }]);
  const widget = { title: "T", summary: "S", html: "<p>x</p>", version: 1 };
  record("read_widget", readWidget as any, [{ type: "card", elements: [], extra: { widget } }], [{ type: "card", elements: [], extra: { widget: { ...widget, title: " T " } } }], [{ type: "card", elements: [], extra: { widget: { ...widget, version: 2 } } }], [{ type: "card", elements: [] }], [{ type: "text", text: "x", extra: { widget } }]);
  record("read_report", readReport as any, [reportBlock(report)], [reportBlock({ ...report, version: 2 })], [{ type: "text", text: "x" }], [{ type: "card", elements: [] }]);
  const message = { id: "m1", version: 3, status: "complete", blocks: [{ type: "text", text: "x" }, reportBlock(report)] };
  record("workbench_published_source", workbench.workbenchPublishedSource as any, ...[message, { ...message, status: "deleted" }, { ...message, blocks: [] }, { ...message, id: "a b" }, { ...message, version: 0 }, { ...message, version: 1.5 }, { ...message, blocks: [...Array.from({ length: 256 }, () => ({ type: "text", text: "" })), reportBlock(report)] }, { ...message, blocks: [...Array.from({ length: 255 }, () => ({ type: "text", text: "" })), reportBlock(report)] }].map(value => [value]));
}

function workbenchCalls() {
  const source = { messageId: "m1", blockIndex: 0, version: 1 }, comment = "c_0123456789";
  const payloads: Record<string, unknown[]> = {
    "chart.open": [{ source }, { source: { ...source, zz: 1 } }, [source], "x"], "chart.update": [{ source }, { source, previousSource: source }, { source, previousSource: {} }], "whiteboard.read": [{}],
    "markdown.create": [{ title: "T", content: "x" }, { title: "" }], "markdown.read": [{ offset: 0, limit: 1 }, { limit: 0 }], "markdown.replace": [{ content: "x" }, {}], "markdown.patch": [{ edits: [{ oldText: "a", newText: "b" }] }, { edits: [] }], "markdown.undo": [{}, { a: 1 }], "markdown.redo": [{}],
    "design.create": [{}, { format: "slides" }, { format: "canvas" }, { format: "x" }, { title: " " }], "design.open": [{}, { format: "slides" }, { format: "canvas" }, null], "design.read": [{ path: "project/a" }, { afterPath: "project/a" }], "design.publish": [{ files: { "project/a": null } }, { files: {} }],
    "design.comments.read": [{ threadId: comment, status: "all" }, { threadId: "x" }, { limit: 51 }], "design.comments.reply": [{ threadId: comment, text: " a " }, { threadId: comment, text: " " }, { threadId: comment, text: "a".repeat(10_001) }], "design.comments.resolve": [{ threadId: comment, status: "open" }, { threadId: comment, status: "all" }],
    "design.history.list": [{}, { version: 1, before: 1 }], "design.history.diff": [{ version: 1, path: "project/a" }, { version: 0, path: "project/a" }], "design.restore": [{ version: 1 }, { version: 1, paths: [] }, { version: 1, paths: ["project/a"] }], "design.unknown": [{}],
  };
  const requests = Object.entries(payloads).flatMap(([operation, values]) => [undefined, ...values].flatMap(payload => [{ operation, payload }, { operation, payload, expectedRevision: 1 }]));
  record("workbench_chart_source_error", workbench.workbenchChartSourceError as any, ...requests.filter(({ operation }) => !operation.startsWith("design")).map(request => [request]));
  record("workbench_markdown_error", workbench.workbenchMarkdownError as any, ...requests.filter(({ operation }) => !operation.startsWith("design")).map(request => [request]));
  record("workbench_design_error", design.workbenchDesignError as any, ...requests.map(request => [request]));
  record("workbench_request_shape_error", workbench.workbenchRequestShapeError as any, ...requests.map(request => [request]));
  record("is_canvas_request", design.isCanvasRequest, ...requests.filter(({ operation }) => /create|open/.test(operation)).map(request => [request]));
  record("is_slides_request", design.isSlidesRequest, ...requests.filter(({ operation }) => /create|open/.test(operation)).map(request => [request]));
  record("design_operation_capability", design.designOperationCapability, ...Object.keys(payloads).map(operation => [operation]));
  const target = { deviceId: "d1", windowId: "w1" };
  record("workbench_opener_only", workbench.workbenchOpenerOnly as any, [undefined], [{ target }], [{ target, openTarget: target }], [{ target: { ...target, tabId: "t1" }, openTarget: target }], [{ target, openTarget: { ...target, windowId: "w2" } }], [{ target, openTarget: { ...target, deviceId: "d2" } }]);
  const canvas: Record<string, unknown> = { nodeId: "n1", ids: ["n1"], prompt: "p", ops: [], x: 1, y: 2 };
  record("is_canvas_tool_name", isCanvasToolName, ...CANVAS_TOOL_NAMES.map(name => [name]), ["x"], [""]);
  record("parse_canvas_tool_input", parseCanvasToolInput as any,
    ...CANVAS_TOOL_NAMES.flatMap(name => [undefined, null, {}, canvas, { ops: [{ type: "add_node" }] }, 1].map(raw => [name, raw])));
}

function otherCalls() {
  const choices = [{ id: "gemini-3-low", efforts: ["low"] }, { id: "gemini-3-high", efforts: ["high"] }, { id: "gemini-3-max", efforts: ["low"] }, { id: "plain", efforts: [] }, { id: "blank", efforts: [""] }, { id: "blank-high", efforts: ["high"] }, { id: "gemini-3", efforts: ["low"] }];
  const models = ["gemini-3-low", "gemini-3-ultra", "gemini-3", "plain", "blank", "", "-low", "a-b-xhigh", "a-HIGH", "a\nb-low"];
  record("antigravity_preset", antigravity.antigravityPreset as any, ...models.map(model => [model]));
  record("antigravity_presets", antigravity.antigravityPresets as any, ...models.map(model => [choices, model]));
  record("supports_bot_message_steer_engine", supportsBotMessageSteerEngine as any, ...[...engines, "x"].map(engine => [engine]));
  record("supports_group_workspaces", supportsGroupWorkspaces, ...[...engines, "x", undefined].map(engine => [engine]));
  record("supports_native_speed_engine", supportsNativeSpeedEngine, ...[...engines, "x", undefined].map(engine => [engine]));
  const tiers = ["fast", " Priority ", "ULTRAFAST", "flex", "slow", "default", "none", "off", "auto", "", "x", undefined, 1];
  record("normalize_codex_service_tier", normalizeCodexServiceTier, ...tiers.map(tier => [tier]));
  record("normalize_omp_service_tier", normalizeOmpServiceTier, ...tiers.map(tier => [tier]));
  record("workspace_labels", workspaceLabels, ...[["/tmp/web"], ["/tmp/shop/api", "/tmp/admin/api"], ["/a/Api", "/b/api", "/c/web"], ["/a/b", "/a/b"], ["/", "C:\\work\\web", "C:\\other\\web"], [], ["/x/api", "/x/x/api"], ["web", "a//web/"]].map(paths => [paths]));
  const states = ["working", "waiting", "killed", "done", "failed", "paused", "unknown"];
  record("swarm_member_status_copy", swarmMemberStatusCopy as any, ...states.flatMap(state => [[state, true], [state, false]]));
  record("is_terminal_swarm_member_state", isTerminalSwarmMemberState as any, ...states.map(state => [state]));
  record("group_project_assign_instructions", groupProjectAssignInstructions, [undefined], ["m1"]);
  record("group_room_member_identity", groupRoomMemberIdentity as any, [{ name: "Bot \"A\"", hostName: "Host 名", memberKey: "k1", botId: "b1" }], [{ name: "A", hostName: "H" }]);
  record("isolated_payload_bytes", isolatedPayloadBytes, ...[{}, { a: "é😀\n" }, [1, null], "x"].map(value => [value]));
  record("pi_session_commands", piSessionCommands as any, [[{ name: "a", source: "skill" }, { name: "a", source: "prompt" }, { name: "b", source: "extension", description: `x\u0000y\n${"z".repeat(1000)}`, path: "/tmp/x" }, { name: "c d", source: "skill" }, { name: "/e", source: "skill" }, { name: "f", source: "other" }, null, 1, [], { name: "g", source: "skill", description: 1 }, { name: "", source: "skill" }]]);
  const task = { id: "t1", label: "T", kind: "subagent", mode: "background", status: "running", canStop: true, startedAt: 1, updatedAt: 2, progress: "s", role: "r", swarmState: "working", model: "m", helper: true, taskKind: "workflow", phase: "p", typeName: "n", groupKey: "g", inspectable: true };
  const snapshots = [{ supported: true, tasks: [task, { ...task, id: "t2", phase: undefined }], foregroundStopScope: "all", swarm: { members: [], posts: [] } }, { supported: false, tasks: [] }];
  record("strip_task_detail_fields", stripTaskDetailFields as any, ...snapshots.map(value => [value]));
  record("strip_swarm_task_fields", stripSwarmTaskFields as any, ...snapshots.map(value => [value]));
  const at = Date.parse("2026-12-25T01:00:00Z"), iso = (offset: number) => new Date(at + offset).toISOString();
  const quota = (windows: unknown[], more = {}) => ({ state: "ready", observedAt: iso(0), constraints: [], pools: [{ windows, balances: [], constraints: [] }], ...more });
  record("quota_reading_expired", quotaReadingExpired as any, ...[quota([]), quota([{ expiresAt: iso(1000) }]), quota([{ expiresAt: iso(-1000) }]), quota([{ expiresAt: iso(1000), resetsAt: iso(-1) }]), quota([{ expiresAt: iso(0) }]), quota([], { observedAt: undefined }), quota([], { observedAt: "x" }), quota([], { observedAt: iso(-60_000) }), quota([], { observedAt: iso(-60_001) }), quota([], { state: "stale" }), quota([], { pools: [] }), quota([], { pools: [{ windows: [], constraints: [], balances: [{ expiresAt: iso(-1) }] }] }), quota([], { pools: [{ windows: [], constraints: [], balances: [{ expiresAt: iso(1) }] }] }), quota([], { constraints: [{ resetsAt: iso(-1) }] }), quota([], { constraints: [{ resetsAt: iso(5) }, {}] }), quota([], { pools: [{ windows: [], balances: [], constraints: [{ resetsAt: iso(0) }] }] })].flatMap(value => [at, at + 1].map(now => [value, now])));
}

export const calls = (): Call[] => {
  list.length = 0;
  questionCalls(); runCalls(); stateCalls(); blockCalls(); workbenchCalls(); otherCalls();
  return list;
};

/** Text to send in fragments: `head`, `unit` repeated, `tail`. */
type Text = { head: string; unit: string; count: number; tail: string };
/** One part of `texts[part[0]]`, with some fields replaced. */
type Step = { at?: number; raw?: string | Json; part?: [number, number, Record<string, unknown>?] } | { clear: true };
type Json = Record<string, unknown>;
const sha = (text: string | Uint8Array) => createHash("sha256").update(text).digest("hex");
const base64 = (...bytes: (string | number)[]) => Buffer.concat(bytes.map(part => typeof part === "string" ? Buffer.from(part) : Buffer.from([part]))).toString("base64");
const spaces = { head: "", unit: " ", count: 204_801 };
const texts: Text[] = [
  { head: base64("{\"type\":\"message\",\"text\":\""), unit: "é名😀", count: 40_000, tail: base64("\"}") },
  { ...spaces, tail: base64("{\"a\":1}") }, { ...spaces, tail: base64("{") }, { ...spaces, tail: base64("\"", 0xff, "\"") }, { ...spaces, tail: base64("\"", 0xc3) },
  { ...spaces, head: base64("\ufeff"), tail: base64("{}") }, { ...spaces, tail: base64("{\"type\":\"frame.fragment\"}") }, { ...spaces, count: 100, tail: base64("1") },
];
const parts = texts.map(({ head, unit, count, tail }) => {
  const bytes = Buffer.concat([Buffer.from(head, "base64"), Buffer.from(unit.repeat(count)), Buffer.from(tail, "base64")]);
  return Array.from({ length: Math.ceil(bytes.length / FRAGMENT_BYTES) }, (_, index) => ({ v: 1, type: "frame.fragment", id: "t1", index, bytes: bytes.length, sha256: sha(bytes), data: bytes.subarray(index * FRAGMENT_BYTES, (index + 1) * FRAGMENT_BYTES).toString("base64") }));
});

/** FrameReader scripts: every step with its result or error and whether a transfer is open. */
export const frames = () => {
  const all = (text: number, more?: Record<string, unknown>): Step[] => parts[text]!.map((_, index) => ({ part: [text, index, ...(more ? [more] as const : [])] }));
  const scripts: { name: string; budget?: number; steps: Step[] }[] = [
    { name: "plain frames", steps: ["{\"type\":\"ping\"}", "1", "null", "\"x\"", "[]", "{", ""].map(raw => ({ raw })) },
    ...texts.map((_, index) => ({ name: `text ${index}`, steps: all(index) })),
    { name: "control frames in between", steps: [{ part: [0, 0] }, ...["ping", "pong", "error", "notice"].map(type => ({ raw: JSON.stringify({ type }) })), { part: [0, 1] }, { part: [0, 2] }] },
    ...[{ type: "message" }, 1, {}, null, [], { type: "Ping" }].map(other => ({ name: `interleaved ${JSON.stringify(other)}`, steps: [{ part: [0, 0] }, { raw: JSON.stringify(other) }, { raw: JSON.stringify(other) }] as Step[] })),
    { name: "bad JSON in between", steps: [{ part: [0, 0] }, { raw: "{" }, { part: [0, 1] }] },
    { name: "in time", steps: [{ at: 0, part: [0, 0] }, { at: 30_000, part: [0, 1] }, { at: 60_000, part: [0, 2] }] },
    { name: "too late", steps: [{ at: 0, part: [0, 0] }, { at: 30_001, part: [0, 1] }, { at: 30_001, part: [0, 0] }] },
    { name: "cleared", steps: [{ part: [0, 0] }, { clear: true }, { part: [0, 1] }, ...all(1)] },
    { name: "same part twice", steps: [{ part: [0, 0] }, { part: [0, 0] }] },
    { name: "starts again", steps: [{ part: [0, 0] }, { part: [1, 0] }, ...all(1)] },
    ...[{ id: "t2" }, { bytes: 360_029 }, { bytes: 1 }, { sha256: sha("x") }].map(more => ({ name: `then ${JSON.stringify(more)}`, steps: [{ part: [0, 0] }, { part: [0, 1, more] }] as Step[] })),
    { name: "wrong digest", steps: all(1, { sha256: sha("x") }) }, { name: "a byte more", steps: all(1, { bytes: 204_809 }) }, { name: "a byte less", steps: all(1, { bytes: 204_807 }) },
    { name: "budget", budget: 204_807, steps: all(1) }, { name: "enough budget", budget: 204_808, steps: all(1) },
    ...["QQ", "QQ=", "QQ==", "Q", "====", "QUJDR", "QUJ DRA==", "QUJDRA==", "QUJDRA=", "QUJDRB==", "QUJ-"].map(data => ({ name: `data ${data}`, steps: [{ part: [1, 0] }, { part: [1, 1, { data }] }] as Step[] })),
    ...[{ v: 2 }, { index: -1 }, { index: 0.5 }, { index: 1 }, { bytes: 0 }, { bytes: 33 * 1024 * 1024 }, { bytes: 204_800 }, { bytes: 204_801 }, { sha256: "x" }, { zz: 1 }, { id: "" }, { data: null }].map(more => ({ name: `first ${JSON.stringify(more)}`, steps: [{ part: [1, 0, more] }] as Step[] })),
    { name: "too large", steps: [1024 * 1024 - 2, 1024 * 1024 - 1].map(count => ({ raw: { "×": ["a", count, "\"", "\""] } })) },
    { name: "too large in bytes", steps: [{ part: [0, 0] }, { raw: { "×": ["é", 512 * 1024, "\"", "\""] } }] },
  ];
  return {
    texts,
    parts: [200 * 1024 - 2, 200 * 1024 - 1, 400 * 1024].map(count => {
      const found = [...frameParts(JSON.stringify("a".repeat(count)))];
      return [count, ...found.map(part => part.length)];
    }),
    scripts: scripts.map(({ name, budget, steps }) => {
      let now = 0;
      const reader = new FrameReader(() => { const hash = createHash("sha256"); return { update: bytes => hash.update(bytes), hex: () => hash.digest("hex") }; }, () => now, undefined, budget);
      return { name, budget, steps: steps.map(step => {
        if ("clear" in step) { reader.clear(); return { ...step, open: reader.hasPendingTransfer() }; }
        now = step.at ?? now;
        const [unit, count, head, tail] = (typeof step.raw === "object" ? step.raw["×"] : ["", 0, "", ""]) as [string, number, string, string];
        const raw = step.part ? JSON.stringify({ ...parts[step.part[0]]![step.part[1]], ...step.part[2] }) : typeof step.raw === "string" ? step.raw : head + unit.repeat(count) + tail;
        let result: Record<string, unknown>;
        try { const value = JSON.stringify(reader.read(raw)); result = value === undefined ? {} : { ok: value.length > 400 ? `#${sha(value).slice(0, 10)}` : value }; }
        catch (error) { result = { error: /^[a-z0-9_]+$/.test((error as Error).message) ? (error as Error).message : (error as Error).name }; }
        return { ...step, ...result, open: reader.hasPendingTransfer() };
      }) };
    }),
  };
};
