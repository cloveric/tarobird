/** Recorded results of the runtime parts, for `crates/runtime`. Everything is
 * synthetic: each case is a small tree of files in a new folder, called <ROOT>
 * in the record. The capabilities have a record of their own, as that part can
 * live in another crate. Run: npx tsx bot-worker/vectors/rtparts.ts [seed] [scale] [folder] */
import { mkdir, mkdtemp, readFile, realpath, rm, symlink, writeFile } from "node:fs/promises";
import { writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

import type { EngineStreamEvent } from "../../src/codex/adapter.js";
import { withChannelProfile } from "../../src/core/channel-profile.js";
import { recoverInterruptedCoreTurns } from "../../src/core/recovery.js";
import { readBotCapabilities } from "../../src/runtime/bot-capabilities.js";
import { readBotDashboard, readDashboardUsage } from "../../src/runtime/bot-dashboard.js";
import { checkBudgetAvailability, loadBudgetUsd, recordBridgeTurnUsage } from "../../src/runtime/bridge-turn.js";
import { applyConversationResumeScope, resolveConversationTurnWorkspace } from "../../src/runtime/conversation-resume.js";
import { readBotDiagnostics } from "../../src/runtime/diagnostics.js";
import { renderEngineEffortSetting, renderEngineModelSetting } from "../../src/runtime/engine-settings-display.js";
import { engineEventTimelineMetadata, shouldPersistEngineTimelineEvent } from "../../src/runtime/timeline-events.js";
import type { InstanceConfig } from "../../src/state/instance-config.js";

const [seed = 5, scale = 1] = process.argv.slice(2, 4).map(Number);
const target = process.argv[4] ?? path.dirname(fileURLToPath(import.meta.url));
let state = seed;
const random = () => {
  state = (state + 0x6d2b79f5) | 0;
  let mixed = Math.imul(state ^ (state >>> 15), 1 | state);
  mixed = (mixed + Math.imul(mixed ^ (mixed >>> 7), 61 | mixed)) ^ mixed;
  return ((mixed ^ (mixed >>> 14)) >>> 0) / 4294967296;
};
const below = (limit: number) => Math.floor(random() * limit);
const pick = <T>(values: readonly T[]): T => values[below(values.length)]!;
const chance = (share: number) => random() < share;
const several = <T>(limit: number, make: (index: number) => T): T[] => Array.from({ length: below(limit + 1) }, (_, index) => make(index));

interface Tree { files: Record<string, string>; links?: Record<string, string>; dirs?: string[] }
const placed = (text: string, root: string) => text.replaceAll("<ROOT>", root);
const masked = (value: unknown, root: string) => JSON.parse(JSON.stringify(value ?? null).replaceAll(root, "<ROOT>")) as unknown;

async function inTree<T>(tree: Tree, work: (root: string) => Promise<T>): Promise<T> {
  const root = await realpath(await mkdtemp(path.join(os.tmpdir(), "rtparts-")));
  try {
    for (const folder of tree.dirs ?? []) await mkdir(path.join(root, folder), { recursive: true });
    for (const [name, text] of Object.entries(tree.files)) {
      await mkdir(path.dirname(path.join(root, name)), { recursive: true });
      await writeFile(path.join(root, name), placed(text, root));
    }
    for (const [name, to] of Object.entries(tree.links ?? {})) {
      await mkdir(path.dirname(path.join(root, name)), { recursive: true });
      await symlink(path.join(root, to), path.join(root, name)).catch(() => undefined);
    }
    return await withChannelProfile("gateway", () => work(root));
  } finally { await rm(root, { recursive: true, force: true }); }
}
const failure = (error: unknown) => ({ error: (error as Error).name });

const secret = "token=fixture-secret";
const texts = ["done", "Bericht für 你", "🙂🙂🙂", secret, `Authorization: Bearer fixture-secret, next`, "a\u0007b\u0085c\nd\te", "x".repeat(300), "中文".repeat(1000), `${"y".repeat(1790)} ${secret}`, "", "api_key: \"fixture-secret\" rest", "🙂".repeat(1000), `{"client_secret":"fixture-secret"}`, "https://example.test/a?token=fixture-secret"];
const at = (index: number) => new Date(Date.UTC(2026, 9, 2, 0, index)).toISOString();
const json = (value: unknown) => JSON.stringify(value);

// ---- timeline events
const scope = { id: "agent-1", kind: "subagent", parentId: "root", label: "Reviewer" };
const events = [
  ...["waiting", "failed"].map((status) => ({ type: "engine_retry", status, reason: "capacity", attempt: 2, delayMs: 5000, sessionId: "native" })),
  { type: "engine_retry", status: "resumed", reason: "rate-limit", attempt: 1, delayMs: 0 },
  { type: "subagent_activity", id: "activity-1", kind: "started", agentId: "child-1", label: "/root/reviewer", model: "fixture-model", effort: "xhigh" },
  { type: "subagent_activity", id: "activity-1", kind: "completed", terminal: true, agentId: "child-1", label: "", sessionId: "s" },
  { type: "background_review_wait", status: "started", sessionId: "s", engine: "codex" }, { type: "native_input_wait", status: "finished" },
  { type: "plan_update", todos: [{ content: "a", status: "pending" }], sessionId: "s" }, { type: "plan_update", todos: [], continuation: true },
  { type: "context_compaction", id: "c", status: "completed", durationMs: 12.5, sessionId: "s" }, { type: "session", sessionId: "s" },
  { type: "assistant_text", text: "tok🙂", delta: true }, { type: "assistant_text", text: "complete 🙂", sessionId: "s" }, { type: "thinking", text: "reasoning" }, { type: "thinking", text: "r", delta: true },
  { type: "tool_use", toolName: "Read", toolInput: { file: "a" }, toolUseId: "t" }, { type: "tool_use", toolName: "Read", sessionId: "s" },
  { type: "tool_result", toolUseId: "t", output: "x", exitCode: 1, isError: true }, { type: "tool_result", toolName: "Bash", toolUseId: "t", output: "x", sessionId: "s" },
  { type: "tool_progress", toolUseId: "tool-1", text: "still running", sessionId: "s" }, { type: "permission_request", toolName: "Bash", toolInput: {} },
  { type: "user_input_request", toolName: "request_user_input_async", toolInput: { questions: [] }, requestId: "r", sessionId: "s" }, { type: "user_input_request", toolName: "request_user_input_async", toolInput: {} },
  { type: "result", text: "done" }, { type: "result", text: "", sessionId: "s", foregroundTaskIds: ["a"] },
  { type: "background_task_started", taskId: "b", origin: "bound", toolUseId: "t", sessionId: "s", description: "d" }, { type: "background_task_started", taskId: "b" },
  { type: "background_task_finished", taskId: "b", origin: "unattributed", status: "completed", summary: "x", outputFile: "/f" }, { type: "background_task_finished", taskId: "b", sessionId: "s" },
  { type: "task_notification", text: "Background build completed.", status: "completed", taskId: "bash-build1", sessionId: "kimi-session-1", suppressUserDelivery: true },
  { type: "task_notification", text: "", origin: "unattributed", reason: "no_result", suppressUserDelivery: false }, { type: "task_notification", text: "z", reason: "engine_exit", origin: "bound" },
];
const inner = [
  { type: "assistant_text", text: "a", delta: true }, { type: "assistant_text", text: "ab", sessionId: "s" }, { type: "thinking", text: "a" }, { type: "tool_use", toolName: "Read" },
  { type: "tool_result", toolUseId: "t", output: "x" }, { type: "tool_progress", toolUseId: "t", text: "x" }, { type: "permission_request", toolName: "Bash" }, { type: "result", text: "xyz" },
  { type: "scope_status", status: "done", text: "bye" }, { type: "scope_status", status: "running" },
];
const timeline = [...events, ...inner.map((event) => ({ type: "scoped", scope, origin: "bound", event })), { type: "scoped", scope: { id: "x", kind: "background", label: "b" }, origin: "unattributed", event: inner[1] }]
  .map((event) => [event, shouldPersistEngineTimelineEvent(event as unknown as EngineStreamEvent), engineEventTimelineMetadata(event as unknown as EngineStreamEvent)]);

// ---- settings display
const settings = ["codex", "claude", "kimi", "deepseek", "antigravity", "pi", "omp", "opencode"].flatMap((engine) => ["zh", "en", "ja"].flatMap((locale) => [undefined, "", "chosen"].flatMap((chosen) =>
  [undefined, { configPath: "/c", model: "default-model", effort: "high" }].map((defaults) => [engine, locale, chosen ?? null, defaults ?? null,
    renderEngineModelSetting(engine as "codex", chosen, defaults, locale), renderEngineEffortSetting(engine as "codex", chosen, defaults, locale)]))));

// ---- recovery
const line = (index: number, message: string, extra: object = {}) => json({ timestamp: at(index), type: "input.received", channel: pick(["gateway", "gateway", "lark"]), chatId: 1, userId: 2, conversationKey: `lark:gw_${below(3)}`, outcome: "accepted",
  metadata: { larkChatId: "gw_a", larkMessageId: message, bridgeChatType: "private", attachments: below(3), extra: "dropped" }, ...extra });
const recovery: unknown[] = [];
for (let round = 0; round < 60 * scale; round += 1) {
  let clock = 0;
  const lines = (count: number) => Array.from({ length: count }, () => {
    const message = `om_${below(8)}`; clock += 1;
    return pick([
      () => line(clock, message), () => line(clock, message), () => line(clock, message, { type: "turn.completed", outcome: "success", metadata: { larkMessageId: message } }),
      () => line(clock, message, { type: "command.handled", metadata: {} }), () => line(clock, message, { type: "command.handled", metadata: undefined }), () => line(clock, message, { channel: "bus" }),
      () => line(clock, message, { metadata: { messageId: message } }), () => line(clock, message, { metadata: { larkMessageId: null, messageId: message, sourceChatId: null } }), () => line(clock, message, { conversationKey: undefined }),
      () => line(clock, message, { type: "turn.started" }), () => "{broken input.received", () => "", () => line(clock, " "), () => line(clock, message, { timestamp: undefined }),
    ])();
  }).join("\n") + "\n";
  const files: Record<string, string> = {};
  for (const suffix of [".2", ".1", ""]) if (!suffix || chance(0.6)) files[`timeline.log.jsonl${suffix}`] = lines(1 + below(12));
  recovery.push(await inTree({ files }, async (root) => {
    const recovered = await recoverInterruptedCoreTurns(root, "fixture");
    const after = await readFile(path.join(root, "timeline.log.jsonl"), "utf8");
    const written = after.slice(files["timeline.log.jsonl"]!.length).split("\n").filter(Boolean).map((text) => text.replace(/^\{"timestamp":"[^"]+"/, "{\"timestamp\":\"<now>\""));
    return { files, recovered, written };
  }));
}

// ---- resume
const resume = (session: string, folder: string, link = false) => ({ sessionId: session, dirName: folder, workspacePath: `<ROOT>/${folder}`, ...(link ? { symlinkPath: `<ROOT>/${folder}-link` } : {}) });
const resumed: unknown[] = [];
for (let round = 0; round < 60 * scale; round += 1) {
  const chats = several(3, (index) => ({ telegramChatId: index, conversationKey: `lark:gw_${index}`, codexSessionId: `session-${below(3)}`, status: "idle", updatedAt: at(index),
    ...pick([{}, {}, { resume: null }, { resume: resume(`session-${index}`, "own") }]) }));
  const config = { engine: pick(["codex", "claude"]), ...(chance(0.7) ? { resume: resume(`session-${below(4)}`, "legacy", chance(0.5)) } : {}), model: "kept" };
  const files: Record<string, string> = { "config.json": json(config) };
  if (chance(0.9)) files["session.json"] = chance(0.05) ? "{broken" : json({ chats });
  const key = `lark:gw_${below(3)}`;
  resumed.push(await inTree({ files }, async (root) => {
    const loaded = JSON.parse(placed(files["config.json"]!, root)) as InstanceConfig;
    await applyConversationResumeScope(root, key, loaded);
    const read = async (name: string) => masked(JSON.parse(await readFile(path.join(root, name), "utf8").catch(() => "null").then((text) => text === "{broken" ? "null" : text)), root);
    return { files, key, resume: masked(loaded.resume, root), config: await read("config.json"), sessions: await read("session.json") };
  }));
}
const workspaces: unknown[] = [];
for (const engine of ["claude", "codex"]) for (const saved of [null, "present", "missing", "file", "file/below", ""]) for (const override of [null, "present", "missing"])
  for (const own of [null, "own", "missing"]) for (const configured of [null, "configured", "missing"]) for (const managed of [true, false]) {
    if (saved !== "missing" && saved !== "file/below" && (own === "missing" || configured === "missing" || !managed)) continue;
    const dirs = ["present", "own", "configured", ...(managed ? ["workspace"] : [])];
    workspaces.push(await inTree({ files: { file: "x" }, dirs }, async (root) => {
      const place = (name: string | null) => name === null ? undefined : name && path.join(root, name);
      const config = { engine, workspacePath: place(configured), ...(saved === null ? {} : { resume: { sessionId: "s", dirName: "d", workspacePath: place(saved) } }) } as InstanceConfig;
      let asked = 0;
      const result = await resolveConversationTurnWorkspace(root, config, () => { asked += 1; return place(own); }, place(override))
        .then((folder) => ({ folder: masked(folder, root) }), (error: Error) => ({ error: error.name, cause: (error.cause as NodeJS.ErrnoException | undefined)?.code ?? null }));
      return { engine, saved, override, own, configured, managed, asked, result };
    }));
  }

// ---- budget and usage
const budgets: unknown[] = [];
for (const config of ["{bad json\n", "null\n", "{}", "{\"budgetUsd\":2.5}", "{\"budgetUsd\":-1}", "{\"budgetUsd\":\"2\"}", null])
  budgets.push([config, await inTree({ files: config === null ? {} : { "config.json": config } }, async (root) => { const log = console.error; console.error = () => undefined; try { return await loadBudgetUsd(root) ?? null; } finally { console.error = log; } })]);
const usages: unknown[] = [];
for (let round = 0; round < 20 * scale; round += 1) {
  const budget = pick([undefined, 0.5, 1, 2.005, 10]);
  const turns = Array.from({ length: 1 + below(6) }, () => chance(0.2) ? null : { inputTokens: below(5000), outputTokens: below(900), ...(chance(0.7) ? { cachedTokens: below(4000) } : {}), ...(chance(0.8) ? { costUsd: Math.round(random() * 8000) / 10000 } : {}),
    // An estimate alone must never reach the budget.
    ...(chance(0.4) ? { estimatedCostUsd: Math.round(random() * 80000) / 10000 } : {}), ...(chance(0.2) ? { unpriced: true as const } : {}) });
  usages.push(await inTree({ files: {} }, async (root) => {
    const steps: unknown[] = [];
    for (const turn of turns) {
      const recorded = await recordBridgeTurnUsage(root, turn ?? undefined, budget);
      const { lastUpdatedAt: _at, daily: _daily, monthly: _monthly, ...totals } = recorded!.usage;
      const exhausted = await Promise.all(["zh", "en"].map((locale) => checkBudgetAvailability(root, budget, locale)));
      steps.push({ totals, reached: recorded!.reachedBudget, messages: exhausted.map((state) => state?.message ?? null) });
    }
    return { budget: budget ?? null, turns, steps };
  }));
}

// ---- diagnostics
const types = ["turn.completed", "turn.retried", "budget.blocked", "service.error", "service.health", "file.rejected", "workflow.failed", "engine.lock.waiting", "crew.run.started", "crew.run.completed", "crew.run.failed", "input.received"];
const record = (index: number) => ({
  ...(chance(0.95) ? { timestamp: at(index) } : chance(0.5) ? { timestamp: "2026-10-02T00:00:00Z" } : {}), type: chance(0.95) ? pick(types) : pick(["made.up", secret, 7]),
  ...(chance(0.8) ? { channel: pick(["gateway", "lark", "telegram", "bus", chance(0.1) ? "nowhere" : "lark"]) } : {}), ...(chance(0.8) ? { outcome: pick(["success", "error", "pending", secret, "z".repeat(100)]) } : {}),
  ...(chance(0.7) ? { chatId: pick([42, 7, -1002, 1.5, 9007199254740991]) } : {}), ...(chance(0.7) ? { conversationKey: pick(["lark:gw_example", "lark:oc_other", "", `lark:gw_${"中".repeat(220)}`]) } : {}),
  ...(chance(0.5) ? { userId: 5 } : {}), ...(chance(0.7) ? { detail: pick(texts) } : {}), ...(chance(0.2) ? { actor: pick<unknown>(["tester", secret, 5, true, null, [1, null, "a"], { a: 1 }]) } : {}),
  ...(chance(0.5) ? { metadata: pick<unknown>([{ reason: "turn_pool" }, { client_secret: "fixture-private", nested: { api_key: "fixture-key", deep: [secret, 1.5e21, null] } }, { note: pick(texts) }, { list: ["中".repeat(2100)] }, "text", null]) } : {}),
});
const diagnosticQueries = [
  {}, { source: "audit" }, { limit: 1 }, { limit: "3" }, { outcome: "error" }, { outcome: "success", limit: 50 }, { channel: "gateway" }, { channel: "lark" }, { chat: "42" }, { chat: "lark:gw_example" }, { chat: "lark:oc_other", type: "turn.retried" }, { type: " turn.completed " }, { type: "" },
  { search: "FIXTURE" }, { search: "你" }, { search: "turn_pool" }, { search: "[redacted]" }, { from: at(5) }, { to: at(8) }, { from: at(3), to: at(9) }, { from: "2026-10-02T00:05:00Z", to: "2026-10-02T00:05:00.000Z" }, { before: "0".repeat(32) }, { before: "hub_12" },
  { limit: 51 }, { limit: 0 }, { path: "/private" }, { from: at(9), to: at(3) }, { source: "other" }, { before: "nope" }, { from: "yesterday" },
];
const diagnostics: unknown[] = [];
const numbered = (page: { events: { id: string }[]; next: string | null; generatedAt?: string }) => {
  const ids = page.events.map((event) => event.id);
  return { ...page, generatedAt: "<now>", events: page.events.map((event, index) => ({ ...event, id: `row ${index}` })), next: page.next === null ? null : `row ${ids.indexOf(page.next)}` };
};
for (let round = 0; round < 24 * scale; round += 1) {
  const files: Record<string, string> = {};
  let index = 0;
  for (const name of ["timeline.log.jsonl", "audit.log.jsonl"]) for (const suffix of [".4", ".2", ".1", ""]) {
    if (suffix && chance(0.5)) continue;
    const lines = several(9, () => chance(0.06) ? pick(["{broken}", "null", "[]", "  ", "", "\ufeff{}", "7"]) : json(record(index++)));
    files[name + suffix] = lines.join(chance(0.1) ? "\r\n" : "\n") + (chance(0.9) ? "\n" : "");
  }
  const links = chance(0.1) ? { "timeline.log.jsonl.3": "timeline.log.jsonl" } : undefined;
  const queries = [...diagnosticQueries.slice(round % 5 * 6, round % 5 * 6 + 6), pick(diagnosticQueries)];
  diagnostics.push(await inTree({ files, links }, async (root) => ({ files, ...(links ? { links } : {}), pages: await Promise.all(queries.map(async (query) => [query, await readBotDiagnostics(root, query).then(numbered, failure)])) })));
}

// ---- dashboard
const usageBucket = () => ({ totalInputTokens: below(1000), totalOutputTokens: below(100), totalCachedTokens: below(50), totalCostUsd: pick([0, 0.125, 12.5]), requestCount: below(9), ...(chance(0.5) ? { unmeteredRequestCount: below(4) } : {}), ...(chance(0.4) ? { estimatedCostUsd: pick([0, 0.00129, 3.5]), estimatedRequestCount: below(4), estimateRatesDate: "2026-12-24" } : {}), ...(chance(0.4) ? { reportedCostRequestCount: below(4) } : {}), ...(chance(0.3) ? { unpricedRequestCount: pick([0, 2, 1.5]) } : {}), lastUpdatedAt: pick([at(1), ""]), ...(chance(0.2) ? { extra: "never shown" } : {}), ...(chance(0.05) ? { requestCount: -1 } : {}) });
const usageFile = () => json({ ...usageBucket(), ...(chance(0.6) ? { daily: Object.fromEntries(several(4, () => [pick(["2026-09-30", "2026-02-30", "2026-02-28", "2024-02-29", "2026-9-1", "day", "2026-13-01"]), usageBucket()])) } : {}), ...(chance(0.6) ? { monthly: Object.fromEntries(several(3, () => [pick(["2026-09", "2026-13", "bad-period", "2026-01"]), usageBucket()])) } : {}), ...(chance(0.1) ? { schemaVersion: pick([1, 2, 99, "x"]) } : {}) });
const cronJob = (index: number) => {
  const runOnce = chance(0.4);
  return { id: (index * 0x01010101 + below(255)).toString(16).padStart(8, "0"), ...(chance(0.7) ? { channel: pick(["lark", "telegram"]) } : {}), chatId: pick([42, -7]), userId: 2, ...(chance(0.6) ? { conversationKey: pick(["lark:gw_shared", "lark:oc_a", secret]) } : {}), ...(chance(0.3) ? { larkChatId: pick(["gw_a", "oc_b"]) } : {}),
    // Only the times that do not depend on the day of the test.
    cronExpr: runOnce || chance(0.5) ? "0 0 31 2 *" : "0 9 * * *", ...(chance(0.6) ? { timezone: pick(["UTC", "Asia/Shanghai"]) } : {}), enabled: chance(0.6), runOnce, ...(runOnce ? { targetAt: pick([at(3), "2031-01-01T00:00:00.000Z", "2030-01-01T00:00:00.000Z"]) } : {}),
    prompt: pick(texts.filter(Boolean)), ...(chance(0.6) ? { description: pick(texts) } : {}), createdAt: at(0), updatedAt: at(1), ...(chance(0.3) ? { deliveryMode: pick(["agent", "notify"]) } : {}), ...(chance(0.4) ? { sessionMode: "reuse", mute: true, silent: true } : {}),
    ...(chance(0.4) ? { lastRunAt: at(4), lastSuccessAt: at(4), lastError: pick(texts), failureCount: 2 } : {}), runHistory: several(3, (run) => ({ ranAt: at(run), success: chance(0.5), ...(chance(0.5) ? { error: pick(texts) } : {}) })), ...(chance(0.02) ? { id: "invalid" } : {}) };
};
const crewRun = () => ({ runId: pick(["a", "b", "ä", secret]), workflow: "research-report", status: pick(["running", "completed", "failed", "cancelled"]), currentStage: pick(["research", "review", "completed"]), coordinator: "tester", chatId: 42, userId: 2, locale: pick(["zh", "en"]), originalPrompt: pick(texts), createdAt: at(0), updatedAt: at(below(4)),
  stages: Object.fromEntries(several(4, () => [pick(["decomposition", "research", "analysis", "writing", "review", "made-up"]), { status: pick(["running", "completed"]), updatedAt: at(2), ...(chance(0.5) ? { detail: pick(texts) } : {}), ...(chance(0.4) ? { verdict: "revise", revisionCount: 1 } : {}), researchPacket: "hidden" }])),
  ...(chance(0.3) ? { lastError: pick(texts) } : {}), ...(chance(0.05) ? { workflow: "other" } : {}), finalOutput: "hidden" });
const configFile = () => json({ ...(chance(0.8) ? { engine: pick(["codex", "claude", "kimi", "deepseek", "antigravity", "pi", "omp", "opencode"]) } : {}), ...(chance(0.7) ? { approvalMode: pick(["normal", "full-auto", "bypass"]) } : {}), ...(chance(0.3) ? { model: pick([secret, "fixture-model", "m".repeat(300)]) } : {}), ...(chance(0.3) ? { effort: pick(["low", "xhigh"]) } : {}),
  ...(chance(0.2) ? { budgetUsd: pick([1.5, 20]) } : {}), ...(chance(0.2) ? { codexRuntime: pick(["process", "app-server"]) } : {}), ...(chance(0.2) ? { antigravityRuntime: pick(["print", "acp"]) } : {}), ...(chance(0.1) ? { antigravityAcpLegacyTurnApproval: true } : {}), ...(chance(0.3) ? { claudePermissionMode: pick(["auto", "acceptEdits"]) } : {}), timezone: pick(["Asia/Shanghai", "UTC"]), ...(chance(0.05) ? { engine: "made-up" } : {}) });
const live = { sampledAt: at(1), activeCount: 1, active: [{ conversation: "lark:gw_a", startedAt: null }], queued: 0, approvals: 1, choices: 0, batches: 0, schedulerAvailable: true };
const dashboards: unknown[] = [];
for (let round = 0; round < 90 * scale; round += 1) {
  const files: Record<string, string> = {};
  const broken = () => pick(["{broken", "null", "[]", "{\"schemaVersion\":3}", "{}"]);
  if (chance(0.85)) files["config.json"] = chance(0.06) ? broken() : configFile();
  if (chance(0.6)) files["session.json"] = chance(0.1) ? broken() : json({ chats: several(4, (index) => ({ telegramChatId: index, conversationKey: `lark:gw_${index}`, codexSessionId: `s${below(2)}`, status: "running", updatedAt: at(1) })) });
  if (chance(0.7)) files["usage.json"] = chance(0.2) ? broken() : usageFile();
  if (chance(0.5)) files["usage.last-good.json"] = chance(0.1) ? broken() : usageFile();
  // Without a time zone of its own a job takes that of the settings.
  if (chance(0.7) && files["config.json"]?.includes("\"timezone\"") && !files["config.json"].includes("made-up")) files["cron-jobs.json"] = chance(0.1) ? broken() : json({ jobs: several(6, cronJob), ...(chance(0.05) ? { schemaVersion: "x" } : {}) });
  for (const name of several(3, (index) => `crew-runs/${index}${pick([".json", ".json", ".json", ".txt"])}`)) files[name] = chance(0.08) ? broken() : json(crewRun());
  const links = chance(0.1) ? { "crew-runs/link.json": "crew-runs/0.json", ...(files["usage.json"] ? {} : { "usage.json": "usage.last-good.json" }) } : undefined;
  const given = pick<unknown>([null, null, live, { ...live, queued: -1 }]);
  dashboards.push(await inTree({ files, links }, async (root) => {
    const page = await readBotDashboard(root, given as null).then((value) => ({ ...value, generatedAt: "<now>", cron: value.cron?.map((job) => ({ ...job, nextRunAt: job.kind === "recurring" && job.nextRunAt ? "<next>" : job.nextRunAt })) ?? null }), failure);
    return { files, ...(links ? { links } : {}), live: given, page, usage: await readDashboardUsage(root) };
  }));
}

// ---- capabilities
const engines = ["codex", "claude", "kimi", "deepseek", "antigravity", "pi", "omp", "opencode"];
const skill = (name: string) => pick([
  `---\nname: ${name}\ndescription: |\n  A useful workflow\n  ${secret}\n---\nPRIVATE BODY\n`, `---\r\nname: ${name}\r\ndescription: See https://example.test/x?token=a now\r\n---\r\nbody`, `---\nname: ${name}\n---`, `---\ndescription: no name\n---\n`, `---\nname: ${name}\ndescription: a: b\n---\n`,
  `---\nname: 12\n---\n`, `# ${name}\n`, `---\n---\n`, `---\nname: "${name}"\ndescription: "\\u4e2d\\u6587 ${"长".repeat(600)}"\nallowed-tools: [Read]\n---\ntext\n---\n`, `---\nname: ${name}\nname: twice\n---\n`,
]);
const names = ["alpha", "Alpha", "beta-tool", "beta_tool", "beta tool", "web_search", "中文工具", "z.9", "z10", secret, "server.with.dot", "n".repeat(230)];
const server = () => pick<unknown>([
  { command: "node", env: { TOKEN: "fixture-secret" } }, { command: "node", enabled: false }, { command: "node", disabled: true }, { type: "http", url: "https://example.test/secret" }, { transport: "sse", url: "x" }, { type: "streamable-http" }, { type: "remote", url: "x" }, { type: "local", command: ["a"] }, { serverUrl: "https://private/secret" }, { httpUrl: "x" }, { type: "odd" }, {}, "text", null, { command: ["x"] }, { args: [] }, { type: "ws" }, { type: null, transport: "stdio" }, { type: 5, transport: "http" }, { url: "" },
]);
const servers = () => Object.fromEntries(several(4, () => [pick(names), server()]));
const toml = () => Object.entries(servers()).filter(([, value]) => value && typeof value === "object" && !Object.values(value).some((field) => field === null || typeof field === "object" && !Array.isArray(field)))
  .map(([name, value]) => `[mcp_servers.${json(name)}]\n${Object.entries(value as object).map(([key, field]) => `${key} = ${json(field)}`).join("\n")}\n`).join("\n");
const jsonc = (value: object) => `// first\n${JSON.stringify(value, null, 2).replace(/\n}$/, ",\n}")}\n/* "last" */\n`;
const configured = () => pick([() => json({ mcpServers: servers() }), () => json({ mcpServers: servers() }), () => "{broken", () => "[]", () => json({ mcpServers: [] })])();
const homeFiles: Record<string, () => Tree["files"]> = {
  codex: () => ({ "home/.codex/config.toml": pick([() => `${toml()}\n[[skills.config]]\npath = "skills/s0/SKILL.md"\nenabled = false\n`, toml, () => "not toml ["])() }),
  claude: () => ({
    "home/.claude.json": json({ mcpServers: servers(), projects: { [pick(["<ROOT>/bot/workspace", "<ROOT>/linked", "/other"])]: { mcpServers: servers(), disabledMcpServers: [pick(names)] }, "/elsewhere": { mcpServers: servers() } } }), "home/.claude/settings.json": json({ enabledPlugins: { "sample@local": chance(0.5) }, disabledMcpjsonServers: [pick(names), 5] }),
    "home/.claude/plugins/installed_plugins.json": json({ plugins: { "sample@local": [{ installPath: "<ROOT>/plugin" }, { installPath: "<ROOT>/plugin", scope: "project" }], "other@x": [{ installPath: "relative" }, { installPath: "<ROOT>/plugin2", projectPath: pick(["<ROOT>/bot/workspace", "/other", 5]) }, null], "odd": {} } }),
    "plugin/skills/report/SKILL.md": skill("report"), "plugin/.mcp.json": chance(0.5) ? json(servers()) : configured(), "plugin2/.claude-plugin/plugin.json": configured(),
  }),
  kimi: () => ({ "home/.kimi-code/mcp.json": configured() }), antigravity: () => ({ "home/.gemini/config/mcp_config.json": configured() }), pi: () => ({ "home/.pi/agent/mcp.json": configured() }), omp: () => ({ "home/.omp/agent/mcp.json": configured() }),
  opencode: () => ({ "home/.config/opencode/opencode.jsonc": jsonc({ mcp: servers(), url: "http://x // no comment, \"quoted\\\" ,}" }), "home/.config/opencode/opencode.json": json({ mcpServers: servers() }) }), deepseek: () => ({ "bot/dsh-home/skills/private/SKILL.md": skill("private") }),
};
const skillFolders: Record<string, [string, string]> = { codex: ["home/.codex/skills", ".agents/skills"], claude: ["home/.claude/skills", ".claude/skills"], kimi: ["home/.kimi-code/skills", ".kimi-code/skills"], antigravity: ["home/.gemini/antigravity-cli/skills", ".agents/skills"], pi: ["home/.pi/agent/skills", ".pi/skills"], omp: ["home/.omp/agent/skills", ".omp/skills"], opencode: ["home/.config/opencode/skills", ".opencode/skills"], deepseek: ["bot/dsh-home/skills", ".dsh/skills"] };
const projectFiles: Record<string, string[]> = { codex: [".codex/config.toml"], claude: [".mcp.json", ".claude/settings.json", ".claude/settings.local.json"], kimi: [".kimi-code/mcp.json"], antigravity: [".agents/mcp_config.json"], pi: [".pi/mcp.json"], omp: [".omp/mcp.json"], opencode: ["opencode.json", "opencode.jsonc"], deepseek: [] };
const capabilities: unknown[] = [];
for (let round = 0; round < 160 * scale; round += 1) {
  const engine = engines[round % engines.length]!;
  const linked = chance(0.2), workspace = linked ? "physical" : "bot/workspace";
  const files: Record<string, string> = {}, links: Record<string, string> = linked ? { linked: "physical" } : {};
  files["bot/config.json"] = json({ ...(engine === "codex" && chance(0.5) ? {} : { engine }), ...(linked ? pick([{ workspacePath: "<ROOT>/linked" }, { workspacePath: null, resume: { workspacePath: "<ROOT>/linked" } }]) : {}) });
  if (chance(0.06)) files["bot/config.json"] = pick(["{bad", "null", "[]", "42", "{\"engine\":\"made-up\"}", "{\"engine\":null}", "{\"workspacePath\":5}", "{\"workspacePath\":\"relative\"}", "{\"resume\":{\"workspacePath\":null}}"]);
  if (chance(0.8)) Object.assign(files, homeFiles[engine]!());
  const [user, project] = skillFolders[engine]!;
  for (const [folder, count] of [[user, 4], [`${workspace}/${project}`, 3], ["home/.agents/skills", 2], [`${workspace}/.agents/skills`, 1]] as const) several(count, (index) => { files[`${folder}/s${index}/SKILL.md`] = skill(pick(names.slice(0, 6))); });
  if (chance(0.4)) files[`${user}/.system/built-in/SKILL.md`] = skill("built-in");
  if (chance(0.3)) { files[`${user}/direct.md`] = skill("direct"); files[`${user}/group/nested/SKILL.md`] = skill("nested"); files[`${user}/node_modules/p/SKILL.md`] = skill("dependency"); files[`${user}/.hidden/SKILL.md`] = skill("hidden"); files[`${user}/s0/child/SKILL.md`] = skill("child"); }
  if (chance(0.3)) links[`${workspace}/${project}/shared`] = `${user}/s0`;
  if (chance(0.1)) links[`${user}/cycle`] = user;
  for (const name of projectFiles[engine]!) if (chance(0.6)) files[`${workspace}/${name}`] = name.endsWith(".toml") ? toml() : name.endsWith(".jsonc") ? jsonc({ mcp: servers() }) : name.includes("settings") ? json({ enabledPlugins: { "sample@local": chance(0.5) }, disabledMcpjsonServers: [pick(names)] }) : configured();
  if (chance(0.3)) files[pick(["bot/bot.env", "home/.tarobot/integrations.env"])] = `BRAVE_API_KEY=${pick(["fixture-secret", ""])}\n`;
  const HOME = "<ROOT>/home";
  const env: Record<string, string> = { HOME, ...(chance(0.1) ? pick<Record<string, string>>([{ PI_CODING_AGENT_DIR: "~/.pi/agent" }, { PI_CODING_AGENT_DIR: "agent" }, { OMP_PROFILE: "work" }, { CODEX_HOME: `${HOME}/.codex` }, { CLAUDE_CONFIG_DIR: `${HOME}/.claude` }, { OPENCODE_CONFIG: `${HOME}/.config/opencode/opencode.json` }, { XDG_CONFIG_HOME: `${HOME}/.config` }, { OMP_CONFIG_DIR: "~/.omp" }]) : {}) };
  const offline = chance(0.15);
  capabilities.push(await inTree({ files, links, dirs: ["home", workspace] }, async (root) => {
    const page = await readBotCapabilities(path.join(root, "bot"), { env: JSON.parse(placed(json(env), root)) as Record<string, string>, offline });
    // The number of a skill comes from the place of its file.
    const entries = page.entries.map((entry) => entry.kind === "skill" ? { ...entry, id: "<skill>" } : entry);
    return { files, links, dirs: ["home", workspace], env, offline, page: masked({ ...page, entries, generatedAt: "<now>" }, root) };
  }));
}

const save = (name: string, result: Record<string, unknown[]>) => {
  writeFileSync(path.join(target, name), `{\n${Object.entries(result).map(([name, cases]) => `${json(name)}: [\n${cases.map((entry) => json(entry)).join(",\n")}\n]`).join(",\n")}\n}\n`);
  console.log(Object.entries(result).map(([name, cases]) => `${name} ${cases.length}`).join(", "));
};
save("rtparts.json", { timeline, settings, recovery, resumed, workspaces, budgets, usages, diagnostics, dashboards });
save("rtparts-capabilities.json", { capabilities });
