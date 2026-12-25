// Results of the DeepSeek modules for bot-worker/crates/engine-deepseek.
// Run: npx tsx bot-worker/vectors/deepseek.ts
// Synthetic data only.
import { mkdir, mkdtemp, readFile, rm, symlink, utimes, writeFile } from "node:fs/promises";
import { writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { normalizeBalanceDecimal, parseDeepSeekAccountBalance } from "../../src/codex/deepseek-account-quota.js";
import { DeepSeekAssistantStream } from "../../src/codex/deepseek-assistant-stream.js";
import { deepseekGoalUsageSchema } from "../../src/codex/deepseek-goal-usage.js";
import { DeepSeekHarnessRunFailure } from "../../src/codex/deepseek-harness-failure.js";
import { prepareDeepSeekHarnessPrivateProfile } from "../../src/codex/deepseek-harness-profile.js";
import { decodeDeepSeekModel, encodeDeepSeekModel, findDeepSeekModel, parseDeepSeekModelCatalog } from "../../src/codex/deepseek-models.js";
import { createDeepSeekOfficeFontPatch, deepSeekOfficeToolTimeout } from "../../src/codex/deepseek-office-fonts.js";
import { deepseekParentGuardEnvironment } from "../../src/codex/deepseek-parent-guard.js";
import { officeSources } from "./deepseek-office-cases.js";

const attempt = <T>(work: () => T) => {
  try { return { value: work() ?? null }; }
  catch (error) { return { error: (error as Error).name === "ZodError" ? "ZodError" : (error as Error).message }; }
};
// A small fixed generator, so a second run records the same cases.
let seed = 20251225;
const random = (below: number) => { seed = (seed * 1103515245 + 12345) % 2147483648; return Math.floor(seed / 2147483648 * below); };
const pick = <T>(items: readonly T[]): T => items[random(items.length)]!;

const names = ["deepseek", "open router", "a/b", "dsh-model:x", "percent%20", "模型", "", "tab\t", "x".repeat(512), "x".repeat(513), "emoji 😀", "line\u2028sep", "nbsp\u00a0"];
const encode = names.flatMap(provider => names.map(model => ({ provider, model, ...attempt(() => encodeDeepSeekModel(provider, model)) })));
const decode = [...encode.flatMap(row => "value" in row ? [row.value] : []), "plain", "/x", "x/", "a/b/c", "dsh-model:a", "dsh-model:/b", "dsh-model:%E0%A4%A/b", "dsh-model:deepseek/v3",
  "dsh-model:a%2fb/c", "dsh-model:a%2Fb/c", "dsh-model:%09/c", "a b/c", "", `a/${"b".repeat(511)}`, "a/b%zz"]
  .map(value => ({ value, result: decodeDeepSeekModel(value) ?? null }));

const group = (id: unknown, models: unknown) => ({ id, models });
const catalogs: unknown[] = [null, [], {}, "x", { groups: [], failures: [], routableProviders: [] }, { groups: [], failures: {}, routableProviders: [] },
  { groups: [group("p", [{ id: "one" }])], failures: [], routableProviders: ["p"], default: { provider: "p", model: "one", reasoningEffort: "high" } },
  { groups: [group("p", [{ id: "one", name: "  One  " }, { id: "one" }])], failures: [], routableProviders: ["p"], default: { provider: "p", model: 1 } },
  { groups: [group("p", [{ id: "one", name: "bad\u0007name", reasoning: { efforts: [{ id: "max" }, { id: "low" }, { id: "persistent" }, { id: "odd" }, null, "x"] } }])], failures: [], routableProviders: ["p"] },
  { groups: [group("p", [{ id: "one", reasoning: null }, { id: "two", reasoning: {} }, { id: "three", reasoning: { efforts: [] } }])], failures: [], routableProviders: ["p"] },
  { groups: [group("p", [{ id: "one", name: "😀".repeat(100) }]), group("q", [{ id: "x/y" }]), group("q/r", [{ id: "z" }]), group(3, []), group("s", {}), null], failures: [], routableProviders: ["p", "q", "q/r", "s"] },
  { groups: [group("p", [{ id: "one" }])], failures: [{ provider: "q", message: "secret" }], routableProviders: ["p"] },
  { groups: [group("p", [{ id: "one" }])], failures: [], routableProviders: [] },
  { groups: [group("p", [null, "x", { id: "x".repeat(511) }, { id: "x".repeat(510) }])], failures: [], routableProviders: ["p"] },
  { groups: Array.from({ length: 257 }, () => group("p", [])), failures: [], routableProviders: ["p"] },
  { groups: [group("p", Array.from({ length: 4097 }, (_, i) => ({ id: `m${i}` })))], failures: [], routableProviders: ["p"] },
  { groups: [], failures: [], routableProviders: [], default: { provider: "a b", model: "c", reasoningEffort: 4 } },
];
const catalog = catalogs.map(value => {
  const result = parseDeepSeekModelCatalog(value);
  return { value: JSON.stringify(value).length > 9000 ? { oversized: Array.isArray((value as { groups: unknown[] }).groups) && (value as { groups: unknown[] }).groups.length > 1 ? "groups" : "models" } : value, result };
});
const choices = [{ id: "" }, { id: "p/one", provider: "p", modelId: "one" }, { id: "q/one", provider: "q", modelId: "one" }, { id: "p/two", provider: "p", modelId: "two" },
  { id: "dsh-model:a%2Fb/c", provider: "a/b", modelId: "c" }, { id: "legacy", modelId: "bare/id" }];
const find = ["", "one", "two", "p/one", "q/two", "dsh-model:a%2Fb/c", "dsh-model:p/two", "a/b/c", "c", "bare/id", "missing", "dsh-model:", "legacy"]
  .map(value => ({ value, id: findDeepSeekModel(choices, value)?.id ?? null }));

const digits = (count: number) => Array.from({ length: count }, () => random(10)).join("");
const balances = ["", " 5 ", "0", "0E-16", "5.000000", "12.5", "0.00001", "1e21", "1E+3", "1e-3", ".5", "5.", ".", "-1", "+1", "0x10", "1e", "1e999", "1e99999999999999999999", "1e-77", "1e-78", "9".repeat(80), "9".repeat(78),
  `0.${"0".repeat(77)}1`, `1.${"2".repeat(78)}`, `12345678901234567890.${"3".repeat(58)}`, `${"7".repeat(75)}.1239`, "007.10", "1_000", "１", "Infinity", "NaN", "0.0000", "100e-2", "1234e-6",
  ...Array.from({ length: 200 }, () => `${digits(random(6))}${pick(["", ".", `.${digits(random(9))}`])}${pick(["", "", `e${pick(["", "+", "-"])}${random(90)}`])}`)]
  .map(value => ({ value, result: normalizeBalanceDecimal(value) }));
const wallet = (currency: unknown, balance: unknown) => ({ currency, balance });
const outcomes: unknown[] = [null, undefined, [], 4, "ready", {}, { status: "failed" }, { status: "ready" }, { status: "other", value: [] }, { status: "ready", value: [] },
  { status: "ready", value: [wallet("cny", "12.5"), wallet(" usd ", 3.25)] }, { status: "ready", value: [wallet("CNY", "1")], bonusWallets: [wallet("CNY", "2e-3")] }, { status: "ready", value: [wallet("CNY", "1")], bonusWallets: null },
  { status: "ready", value: [wallet("CNY", "1")], bonusWallets: {} }, { status: "ready", value: [wallet("CNY", "1"), wallet("cny", "2")] }, { status: "ready", value: [wallet("C NY", "1")] }, { status: "ready", value: [wallet("CNY", "-1")] },
  { status: "ready", value: [wallet("CNY", true)] }, { status: "ready", value: [null] }, { status: "ready", value: [[]] }, { status: "ready", value: [wallet(1, "1")] }, { status: "ready", value: Array.from({ length: 9 }, (_, i) => wallet(`C${i}`, "1")) },
  { status: "ready", value: [wallet("CNY", 1e21), wallet("USD", 1e-7), wallet("EUR", 0.1)] }];
const quota = outcomes.flatMap(outcome => [true, false].map(hasApiKey => ({ outcome: outcome === undefined ? "undefined" : outcome, hasApiKey, ...attempt(() => parseDeepSeekAccountBalance(outcome, { now: 1766600000123, hasApiKey })) })));

const chunk = (type: string, text?: unknown) => ({ type, ...(text === undefined ? {} : { text }) });
const base = { attemptId: "a1", revision: 1 };
const start = (revision: number, extra: object = {}) => ({ type: "start", attemptId: "a1", revision, startedAfterSeq: -1, turn: 2, step: 0, ...extra });
const delta = (revision: number, index: number, value: unknown, extra: object = {}) => ({ type: "chunk", attemptId: "a1", revision, index, time: 5, chunk: value, ...extra });
const end = (revision: number, index: number, outcome: unknown = { kind: "abandoned" }) => ({ type: "end", attemptId: "a1", revision, index, outcome });
const baseline = (stream: unknown[], nextIndex: number, extra: object = {}) => ({ revision: 4, activeAttempt: { attemptId: "a1", startedAfterSeq: 3, turn: 1, step: 1, nextIndex, stream, ...extra } });
const scripts: { op: "replace" | "accept"; value: unknown }[][] = [
  [start(1), delta(2, 0, chunk("text-delta", "He")), delta(3, 1, chunk("reasoning-delta", "why")), delta(4, 2, chunk("text-delta", "llo 😀")), delta(5, 3, chunk("usage")), delta(6, 4, chunk("text-delta", "!")), end(7, 5, { kind: "committed", eventType: "assistant/message", seq: 9 }), delta(8, 5, chunk("text-delta", "late"))],
  [start(1), delta(3, 0, chunk("text-delta", "gap")), delta(4, 1, chunk("text-delta", "after")), start(5), delta(6, 1, chunk("text-delta", "index")), start(4), start(9), delta(10, 0, chunk("text-delta", "x"), { attemptId: "a2" })],
  [start(1), delta(2, 0, chunk("text-delta", 5)), delta(2, 0, chunk("text-delta", "ok")), { type: "odd", ...base }, end(3, 1, { kind: "committed", eventType: "other", seq: 1 }), start(4, { startedAfterSeq: -2 }), start(4, { turn: 1.5 }), delta(3, 1, chunk("text-delta", ""))],
].map(values => values.map(value => ({ op: "accept" as const, value })));
scripts.push([
  { op: "replace", value: baseline([{ type: "text-chunks", time0: 1, index: 0, dt: [1], texts: ["a", "b"] }, { type: "reasoning-chunks", time0: 1, index: 2, dt: [], texts: ["r"] }, { type: "tool-call-chunks", time0: 1, index: 3, dt: [2], id: "t", args: ["{", "}"] }, { type: "chunk", time: 1, chunk: chunk("text-delta", "c") }], 6) },
  { op: "accept", value: delta(5, 6, chunk("text-delta", "d")) }, { op: "accept", value: delta(5, 7, chunk("text-delta", "same revision")) },
  { op: "replace", value: { revision: 3 } }, { op: "accept", value: delta(4, 7, chunk("text-delta", "e")) }, { op: "accept", value: start(5) },
  { op: "replace", value: baseline([{ type: "text-chunks", time0: 1, index: 0, dt: [], texts: ["a", "b"] }], 2) }, { op: "accept", value: delta(6, 0, chunk("text-delta", "kept")) },
  { op: "replace", value: baseline([{ type: "text-chunks", time0: 1, index: 0, dt: [1], texts: ["a", "b"] }], 3) }, { op: "replace", value: baseline([{ type: "text-chunks", time0: 1, index: 0, dt: [], texts: [] }], 0) },
  { op: "replace", value: baseline([{ type: "chunk", time: 1, chunk: chunk("reasoning-delta") }], 1) }, { op: "replace", value: null }, { op: "replace", value: { revision: 1, activeAttempt: null } },
]);
const stream = scripts.map(script => {
  const state = new DeepSeekAssistantStream();
  return script.map(({ op, value }) => ({ op, input: value, ...attempt(() => state[op](value)) }));
});

const messages = ["plain", "Tool call \"edit\" failed\n\nReceived arguments:\n{secret}", "DeepSeek Harness agent failed: Tool call \"a\nb\" x\r\n\r\nReceived arguments:\r\n{}", " Tool call \"edit\"\n\nReceived arguments:\n", "Tool call \"edit\"\n\nReceived arguments:"];
const failures = messages.flatMap(message => (["turn-end", "reply-stream", "agent-error", "result-delivery", "prompt-rpc"] as const).flatMap(origin =>
  [["error", "INVALID_TOOL_ARGUMENTS", 400], ["max-tokens", "HTTP_503", 503], ["ended", "session/writer-held", 99], ["odd", "HTTP_600", 600], ["forked", 5, "400"], ["refusal", "QUOTA", 429.5], ["interrupted", undefined, undefined]]
    .map(([status, code, httpStatus]) => {
      const failure = new DeepSeekHarnessRunFailure(message, origin, status as string, { code, httpStatus });
      return { message, origin, status, code: code ?? null, httpStatus: httpStatus ?? null, result: { message: failure.message, status: failure.status, code: failure.code ?? null, httpStatus: failure.httpStatus ?? null } };
    })));

const usages = [{ goalId: null, tokensUsed: 0 }, { goalId: "", tokensUsed: 0 }, { goalId: "g", tokensUsed: 1.5 }, { goalId: "g", tokensUsed: -1 }, { goalId: "g", tokensUsed: 9007199254740991 }, { goalId: "g", tokensUsed: 9007199254740992 },
  { goalId: "g", tokensUsed: 1, error: "overflow" }, { goalId: "g", tokensUsed: 1, error: "x" }, { goalId: "g", tokensUsed: 1, more: 1 }, { tokensUsed: 1 }, null].map(value => ({ value, ok: deepseekGoalUsageSchema.safeParse(value).success }));

const guard = [{}, { NODE_OPTIONS: "" }, { PATH: "/bin", NODE_OPTIONS: "--max-old-space-size=512", TAROCUB_DSH_PARENT_PID: "7", Z: "1" }]
  .map(env => ({ env, result: Object.entries(deepseekParentGuardEnvironment(env)).map(([key, value]) => [key, key === "TAROCUB_DSH_PARENT_PID" ? "pid" : value]) }));

const fontRoots = ["/System/Library/Fonts", "/Library/Fonts", "/Users/example/Library/Fonts", "/System/Library/AssetsV2/com_apple_MobileAsset_Font7"];
const office = officeSources.map(source => ({ source, patch: attempt(() => createDeepSeekOfficeFontPatch(source, fontRoots)), timeout: attempt(() => deepSeekOfficeToolTimeout(source)) }));

async function manifest(): Promise<string> {
  const root = await mkdtemp(path.join(os.tmpdir(), "deepseek-vectors-"));
  try {
    const shared = path.join(root, "shared", "profiles", "web");
    const files = ["package.json", "123", "7", "node_modules/a_b/index.js", "node_modules/a-b/index.js", "node_modules/a.b/index.js", "node_modules/a/index.js", "node_modules/B/index.js", "node_modules/@scope/x/index.js",
      "node_modules/.modules.yaml", "node_modules/a/LICENSE", "node_modules/a/license.txt", "node_modules/a/README.md", "node_modules/a/dist/$x~y#z.js", "node_modules/a/dist/é.js", "node_modules/a/dist/10.js", "node_modules/a/dist/9.js"];
    for (const [index, file] of files.entries()) {
      const target = path.join(shared, ...file.split("/"));
      await mkdir(path.dirname(target), { recursive: true });
      await writeFile(target, `${index}\n`);
      await utimes(target, 1766600000 + index / 7, 1766600000 + index / 7);
    }
    await symlink("a/index.js", path.join(shared, "node_modules", "link.js"), "file");
    const home = path.join(root, "private");
    await mkdir(home);
    const { profileDir } = await prepareDeepSeekHarnessPrivateProfile({ sharedHome: path.join(root, "shared"), privateHome: home });
    return await readFile(path.join(profileDir, ".tarobird-profile-mirror.json"), "utf8");
  } finally {
    await rm(root, { recursive: true, force: true });
  }
}

writeFileSync(new URL("./deepseek.json", import.meta.url), `${JSON.stringify({ encode, decode, catalog, choices, find, balances, quota, stream, failures, usages, guard, office, manifest: await manifest() }, null, 1)}\n`);
