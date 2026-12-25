// Records how the schemas and the settings reader of src/state judge valid,
// odd and damaged data. Run with `npx tsx bot-worker/vectors/state-schemas.ts`;
// replayed by crates/state/src/vector_tests.rs.
import { createHash } from "node:crypto";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import type { z } from "zod";

import { historyNativeAnchorSchema, historyNativeResultSchema } from "../../src/client-protocol/conversation-history.js";
import { AccessStateSchema } from "../../src/state/access-state-schema.js";
import { AuditEventSchema } from "../../src/state/audit-log-schema.js";
import { ConfigFileSchema } from "../../src/state/config-file-schema.js";
import { CronStoreStateSchema } from "../../src/state/cron-store-schema.js";
import { DeliveryBodyRefSchema } from "../../src/state/delivery-body-store.js";
import { FileWorkflowStateSchema } from "../../src/state/file-workflow-schema.js";
import type { InstanceEngine } from "../../src/state/instance-config.js";
import { InstanceLockRecordSchema } from "../../src/state/instance-lock-schema.js";
import { SessionStateSchema } from "../../src/state/session-state-schema.js";
import { TimelineEventSchema } from "../../src/state/timeline-log-schema.js";
import { UsageRecordSchema } from "../../src/state/usage-state-schema.js";

// The default time zone is found when the module loads.
process.env.CCTB_TIMEZONE = "Pacific/Chatham";
const { applyEngineSelection, loadInstanceConfig, readValidatedConfigFile } = await import("../../src/state/instance-config.js");

const at = "2026-12-25T01:02:03.456Z", uuid = "0b0a7a3e-6f3b-4c55-9a53-0d6b1c1f2a3b";
const resume = { sessionId: "native-1", dirName: "project", workspacePath: "/w", symlinkPath: "/link", more: 1 };
const usage = { totalInputTokens: 1, totalOutputTokens: 2, totalCachedTokens: 0, totalCostUsd: 0.25, requestCount: 3, unmeteredRequestCount: 1, lastUpdatedAt: at, extra: true,
  estimatedCostUsd: 0.5, estimateRatesDate: "2026-12-24", estimatedRequestCount: 1, reportedCostRequestCount: 1, unpricedRequestCount: 1 };

const samples: Record<string, [z.ZodTypeAny, unknown]> = {
  lock: [InstanceLockRecordSchema, { pid: 12, token: "t", acquiredAt: at, bootId: `darwin:${uuid.toUpperCase()}`, processBirth: "darwin:123", machineId: `win32:${uuid}`, note: 1 }],
  audit: [AuditEventSchema, { timestamp: at, type: "update.handle", instanceName: "a", chatId: 1, messageThreadId: 2, conversationKey: "k", userId: 3, updateId: 4, outcome: "ok", detail: "d", metadata: { a: [1] }, extra: 1 }],
  timeline: [TimelineEventSchema, { timestamp: at, type: "turn.started", instanceName: "a", channel: "lark", chatId: 1, messageThreadId: 2, conversationKey: "k", userId: 3, updateId: 4, outcome: "ok", detail: "d", metadata: { a: null }, extra: 1 }],
  session: [SessionStateSchema, { schemaVersion: 2, extra: 1, chats: [{
    telegramChatId: 1, telegramThreadId: 2, conversationKey: "k", codexSessionId: "s", status: "idle", updatedAt: at, resume, suspendedPrevious: { sessionId: null, resume }, historyGeneration: uuid, historyRevision: uuid,
    historyFence: { operationId: "op", sourceRevision: uuid }, historyLastOperation: { operationId: "op", signature: "a".repeat(64), revision: uuid }, extra: 1,
  }] }],
  usage: [UsageRecordSchema, { ...usage, daily: { "2026-12-25": usage }, monthly: { "2026-12": usage } }],
  access: [AccessStateSchema, { schemaVersion: 2, multiChat: true, policy: "pairing", pairedUsers: [{ telegramUserId: 1, telegramChatId: 2, pairedAt: at, extra: 1 }], allowlist: [1, 2], pendingPairs: [{ code: "ABC", telegramUserId: 1, telegramChatId: 2, expiresAt: at }], extra: 1 }],
  cron: [CronStoreStateSchema, { schemaVersion: 2, jobs: [{
    id: "0a1b2c3d", channel: "lark", chatId: 1, messageThreadId: 2, userId: 3, chatType: "group", conversationKey: "k", larkChatId: "c", larkThreadId: "t", larkMessageId: "m", locale: " zh ", cronExpr: "* * * * *", timezone: "Asia/Shanghai",
    prompt: "p", description: "d", enabled: false, runOnce: true, targetAt: at, sessionMode: "reuse", deliveryMode: "notify", mute: true, silent: true, timeoutMins: 5, maxFailures: 4, createdAt: at, updatedAt: at, lastRunAt: at, lastSuccessAt: at,
    lastError: "e", failureCount: 1, runHistory: [{ ranAt: at, success: false, error: "e" }], runOnceExecution: { id: uuid, startedAt: at, trigger: "manual", status: "started", pid: 4, bootId: "b", processBirth: "p", machineId: "m" }, extra: 1,
  }] }],
  workflow: [FileWorkflowStateSchema, { schemaVersion: 2, records: [{ uploadId: "u", chatId: 1, userId: 2, kind: "archive", status: "preparing", sourceFiles: ["a"], derivedFiles: [], summary: "s", summaryMessageId: 3, extractedPath: "/x", createdAt: at, updatedAt: at, extra: 1 }] }],
  body: [DeliveryBodyRefSchema, { sha256: "a".repeat(64), bytes: 6 }],
  nativeResult: [historyNativeResultSchema, { outcome: "applied", reason: "busy", sourceSessionId: "a", destinationSessionId: "b", nativeHead: "", excludedNativeInputIds: ["x"], forkBoundary: "after-turn" }],
  nativeAnchor: [historyNativeAnchorSchema, { sessionId: "a", inputId: "b", rewind: true, fork: true, forkBoundary: "before-input", data: { a: "x", b: 1, c: null } }],
  config: [ConfigFileSchema, {
    engine: "claude", customAgentId: "x", role: "dispatcher", approvalMode: "normal", claudePermissionMode: "auto", kimiAutoNeverAskAcknowledged: true, codexRuntime: "process", antigravityRuntime: "acp", antigravityAcpLegacyTurnApproval: true, locale: "zh-CN",
    verbosity: 2, budgetUsd: 1.5, effort: "high", deepseekConfigSource: "web", model: " opus ", claudeChrome: true, _clientChromeRevision: uuid, codexServiceTier: "fast", claudeFastMode: true, ompServiceTier: "flex", _clientSpeedRevision: uuid, elementStream: false,
    disableRuntimeTimeout: true, steerEnabled: false, steerWindowSeconds: 5, timezone: "Asia/Shanghai", resume, workspacePath: " /w ", workspaceProfiles: [{ name: "b", path: "/b", updatedAt: at }, { name: " a ", path: " /a " }],
    groupMode: { enabled: true, allowedChatIds: [-1, 2, 2], listenAllChatIds: [3] }, meeting: { enabled: true, autoJoinOnInvite: true, trigger: " hey ", transcriptKeep: 50, respondIn: "both", pollIntervalMs: 2000, summaryOnEnd: true }, bus: { any: 1 }, future: [1],
  }],
};
// `undefined` (first) removes the key.
const values: unknown[] = [undefined, null, "", " ", "x", "zh", "0", 0, 1, -1, 1.5, 2 ** 53, 1e21, true, false, [], [1], ["a", ""], {}, { a: 1 }, "x".repeat(65), "y".repeat(301), "z".repeat(4001), uuid, uuid.toUpperCase(), "A".repeat(64),
  "2026-12-25", "2026-12-25T01:02:03Z", "2026-13-25T01:02:03.000Z", "2026-02-30T01:02:03.000Z", "+012026-12-25T01:02:03.000Z", "darwin:1", `linux:${uuid}`, `win32:${uuid.toUpperCase()}`, "UTC", "asia/shanghai", "Nowhere/City", "ABCDEF01", "abcdef01", "normal", "full-auto", "bypass"];

type Step = string | number;
function paths(value: unknown, prefix: Step[] = []): Step[][] {
  const inner = Array.isArray(value) ? value.flatMap((item, index) => paths(item, [...prefix, index])) : value && typeof value === "object" ? Object.entries(value).flatMap(([key, item]) => paths(item, [...prefix, key])) : [];
  return [prefix, ...inner];
}
function changed(sample: unknown, changes: Array<[Step[], unknown]>): unknown {
  let copy = structuredClone(sample) as unknown;
  for (const [steps, value] of changes) {
    if (!steps.length) { copy = value; continue; }
    let parent = copy as Record<Step, unknown> | undefined;
    for (const step of steps.slice(0, -1)) parent = parent && typeof parent === "object" ? parent[step] as Record<Step, unknown> : undefined;
    const last = steps.at(-1)!;
    if (!parent || typeof parent !== "object" || !(last in parent)) continue;
    if (value !== undefined) parent[last] = structuredClone(value);
    else if (Array.isArray(parent)) parent.splice(last as number, 1);
    else delete parent[last];
  }
  return copy;
}
let seed = 20_261_225;
const random = (below: number) => { seed = (Math.imul(seed, 1_103_515_245) + 12_345) & 0x7fffffff; return (seed >>> 8) % below; };
const short = (text: string) => createHash("sha256").update(text).digest("hex").slice(0, 12);
/** Both sides describe an outcome as one text; only its hash is stored. */
function judge(schema: z.ZodTypeAny, input: unknown): string {
  const result = schema.safeParse(input);
  return result.success ? `ok ${JSON.stringify(result.data)}` : result.error.issues.map(issue => `${issue.path.join(".")}: ${issue.message}`).join("\n");
}

const schemas = Object.entries(samples).map(([name, [schema, value]]) => {
  const sample = JSON.parse(JSON.stringify(value)) as unknown; // no shared parts
  const all = paths(sample);
  const single = all.map(steps => values.map(value => short(judge(schema, changed(sample, [[steps, value]])))).join(""));
  const double: Array<[number, number, number, number, string]> = [];
  for (let round = 0; round < 300; round++) {
    const [a, x, b, y] = [random(all.length), random(values.length), random(all.length), random(values.length)];
    double.push([a, x, b, y, short(judge(schema, changed(sample, [[all[a]!, values[x]], [all[b]!, values[y]]])))]);
  }
  return { name, sample, paths: all, valid: judge(schema, sample), single, double };
});

// The settings reader: what it returns to an engine, and with every default.
const root = mkdtempSync(path.join(os.tmpdir(), "state-schemas-")), file = path.join(root, "config.json"), log = console.error;
const env = { HOME: root, USERPROFILE: root, CODEX_HOME: path.join(root, "none") };
Object.assign(process.env, env);
console.error = () => {};
async function read(text: string) {
  writeFileSync(file, text);
  const reading = async (options: object) => readValidatedConfigFile(file, { ...options, codexEnv: env }).then(value => JSON.stringify(value), error => `${(error as Error).name} ${(error as Error).message}`);
  const { timezone, ...loaded } = await loadInstanceConfig(root);
  return [await reading({}), await reading({ forExecution: true }), await reading({ requireValidBudget: true }), JSON.stringify({ ...loaded, timezone })].join("\n");
}
const config = JSON.parse(JSON.stringify(samples.config![1])) as unknown, configPaths = paths(config);
const models = ["", "opus", "haiku", "claude-opus-4-5", "claude-sonnet-4-6[1m]", "claude-haiku-4.5", "claude-opus-4-20250514", "claude-opus-4", "claude-opus-4-1", "sonnet-4-0", "gpt-6.3-astra", "gpt-6-luna", "gpt-5.5", "GPT-5.4 ", "own-model", "provider/model"];
const engines: InstanceEngine[] = ["codex", "claude", "antigravity", "kimi", "deepseek", "pi", "omp", "opencode", "custom-acp"];
const efforts = ["off", "minimal", "low", "medium", "high", "xhigh", "max", "ultra", "persistent"];
const single: string[] = [], choices: string[] = [];
for (const steps of configPaths) {
  let row = "";
  for (const value of values) row += short(await read(JSON.stringify(changed(config, [[steps, value]])) ?? "undefined"));
  single.push(row);
}
for (const engine of engines) for (const model of models) {
  let row = "";
  for (const effort of efforts) row += short(await read(JSON.stringify({ engine, model, effort })));
  choices.push(row);
}
const texts: Array<[string, string]> = [];
for (const text of ["", "{", "null", "[]", "3", "\"x\"", "\ufeff{}", "{\"engine\":\"claude\"} x", "{\"larkElementStream\":true,\"larkSteerEnabled\":null,\"larkSteerWindowSeconds\":\"5\",\"steerWindowSeconds\":7}", "{\"engine\":\"pi\",\"role\":\"dispatcher\"}", "{\"budgetUsd\":0}",
  "{\"engine\":\"custom-acp\",\"customAgentId\":\" a \"}", "{\"engine\":\"custom-acp\",\"customAgentId\":\"  \"}", "{\"engine\":\"antigravity\",\"antigravityRuntime\":\"acp\",\"approvalMode\":\"normal\",\"antigravityAcpLegacyTurnApproval\":true}",
  "{\"workspaceProfiles\":[{\"name\":\"乙\",\"path\":\"/1\"},{\"name\":\"b\",\"path\":\"/2\",\"updatedAt\":\" \"},{\"name\":\"B\",\"path\":\"/3\",\"updatedAt\":\" x \"},{\"name\":\"a\",\"path\":\"/4\"},{\"name\":\"b\",\"path\":\"/5\"}]}"]) texts.push([text, short(await read(text))]);

const selections: Array<[number, string, string]> = [];
const approvals = [undefined, null, "typo", "normal", "full-auto", "bypass"];
const befores: Array<Record<string, unknown>> = [];
for (const engine of [undefined, "unknown", ...engines]) for (const approvalMode of approvals) befores.push({
  engine, note: 1, approvalMode, model: approvals.indexOf(approvalMode) % 2 ? " m " : approvals.indexOf(approvalMode) ? " " : undefined, effort: ["high", "ultra", "off", 5, undefined, "low"][(befores.length * 5) % 6], customAgentId: "x", codexServiceTier: "fast", claudeFastMode: true, ompServiceTier: "flex",
  kimiAutoNeverAskAcknowledged: befores.length % 3 ? true : undefined, role: befores.length % 7 ? undefined : "dispatcher",
});
const plain = befores.map(before => JSON.parse(JSON.stringify(before)) as Record<string, unknown>);
plain.forEach((before, index) => {
  for (const engine of engines) {
    const target = structuredClone(before);
    let outcome: string;
    try { outcome = `${JSON.stringify(applyEngineSelection(target, engine))} ${JSON.stringify(target)}`; } catch (error) { outcome = (error as Error).message; }
    selections.push([index, engine, short(outcome)]);
  }
});
console.error = log;
rmSync(root, { recursive: true, force: true });
writeFileSync(new URL("./state-schemas.json", import.meta.url), `${JSON.stringify({ values: values.map(value => value === undefined ? { undefined: true } : value), schemas, config: { single, choices, models, engines, efforts, texts }, selections: { befores: plain, results: selections } })}\n`);
