/**
 * What the original writes to `<stateDir>/pi/state.json` and answers, for sequences of operations on
 * `PiSessionStore`; `tests/pi/store.rs` of `tb-engine-pi` does the same and compares every answer and
 * the file's text. Times are written as `T`.
 *   npx tsx bot-worker/vectors/pi-session-store.ts
 */
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

import { PiSessionStore } from "../../src/codex/pi-session-store.js";

type Step = [name: string, ...args: unknown[]];
const model = (provider: string, modelId: string) => ({ provider, modelId });
const none = { $undefined: true };
const state = (sessions: unknown, trust: unknown = {}, extra: Record<string, unknown> = {}) => JSON.stringify({ version: 1, sessions, trust, ...extra });
const hash = "0123456789abcdef0123456789abcdef";

const sequences: Step[][] = [
  [["record", "s1"], ["updateRecord", "s1", { appliedBotDefault: "abc", modelSource: "bot-default", botDefaultModel: model("p", "m/with/slash") }], ["record", "s1"], ["reopen"], ["record", "s1"]],
  [
    ["updateRecord", "s1", { appliedBotDefault: "abc", modelSource: "bot-default", botDefaultModel: model("p", "m") }], ["updateRecord", "s1", { modelSource: "session", botDefaultModel: none }],
    ["updateRecord", "s2", { externalPath: "/synthetic/elsewhere/s2.jsonl", appliedBotModelDefault: hash, appliedBotThinkingDefault: hash }], ["updateRecord", "s1", {}], ["reopen"], ["record", "s1"], ["record", "s2"],
  ],
  [["updateRecordIf", "s1", { modelSource: "session" }, false], ["updateRecordIf", "s1", { modelSource: "session" }, true], ["updateRecordIf", "s1", { modelSource: "ticket" }, false], ["record", "s1"]],
  [
    ["updateRecord", "parent", { appliedBotDefault: "fp", modelSource: "session", botDefaultModel: model("p", "m"), externalPath: "/synthetic/elsewhere/parent.jsonl" }],
    ["inheritRecord", "parent", "child"], ["record", "child"], ["inheritRecord", "never-seen", "orphan"], ["record", "orphan"], ["inheritRecord", "child", "parent"], ["record", "parent"],
  ],
  [
    ["trustDecision", "/synthetic/one"], ["setTrustDecision", "/synthetic/one", "yes"], ["setTrustDecision", "/synthetic/two/", "no"], ["trustDecision", "/synthetic/one/"], ["trustDecision", "/synthetic/one/sub/.."],
    ["trustDecision", "/synthetic/two"], ["trustDecision", "/synthetic/one/sub"], ["setTrustDecision", "/synthetic/one", "no"], ["setTrustDecision", "/synthetic/项目", "yes"], ["reopen"], ["trustDecision", "/synthetic/one"], ["trustDecision", "/synthetic/项目"],
  ],
  [["scopedModels"], ["setScopedModels", ["provider/model", "other/*"]], ["scopedModels"], ["setScopedModels", ["  a/b ", "", "a/b", "x".repeat(600), "é/ü"]], ["reopen"], ["scopedModels"], ["setScopedModels", []], ["scopedModels"], ["setScopedModels", Array.from({ length: 300 }, (_, index) => `p/m${index}`)], ["scopedModels"]],
  // Files another version, an owner or a crash left behind.
  ...[
    "this is not json", "[1,2]", "null", "7", "", "{}", "{\"version\":2}", state(["a"], "yes"), state({ s1: null, s2: 7, s3: "x", s4: [] }), `\uFEFF${state({ s1: { appliedBotDefault: "bom" } })}`,
    state({ s1: { appliedBotDefault: "old", fromANewerBuild: 7, nested: { a: [1, null] } } }, {}, { fromANewerBuild: { x: 1 }, scopedModels: ["a/b"] }),
    state({
      legacy: { appliedBotDefault: "legacy", appliedBotModelDefault: 17, appliedBotThinkingDefault: { invalid: true }, futureField: "retained" }, valid: { appliedBotModelDefault: hash, appliedBotThinkingDefault: hash },
      s1: { appliedBotDefault: 5, modelSource: "nobody", botDefaultModel: { provider: "p" }, externalPath: 3, touchedAt: "yesterday" }, s2: { botDefaultModel: { provider: "p", modelId: "m", extra: 1 }, modelSource: "ticket", touchedAt: 5 },
      s3: { botDefaultModel: { provider: "", modelId: "m" }, externalPath: "", touchedAt: -1 }, "": { appliedBotDefault: "no id" }, "../s": { appliedBotDefault: "odd id" },
    }, { a: "yes", b: "no", c: "maybe", d: 1 }),
    state({}, {}, { scopedModels: "a/b" }), state({}, {}, { scopedModels: ["a/b", 7, null, "", "c/d"] }), state({ __proto__x: {}, constructor: { appliedBotDefault: "name" }, toString: { modelSource: "session" } }),
    state({ s1: { appliedBotDefault: "\u2028 é 图 \"\\ \u0001", touchedAt: 1.5 } }), state(Object.fromEntries(Array.from({ length: 12 }, (_, index) => [`${11 - index}`, { touchedAt: index }]))),
  ].map((text): Step[] => [
    ["file", text], ["record", "s1"], ["record", "s2"], ["record", "s3"], ["record", "legacy"], ["record", "valid"], ["record", "constructor"], ["trustDecision", "/synthetic/one"], ["scopedModels"],
    ["updateRecord", "s1", { appliedBotDefault: "new" }], ["inheritRecord", "s2", "s4"], ["setTrustDecision", "/synthetic/one", "yes"], ["setScopedModels", ["z/z"]], ["reopen"], ["record", "s1"], ["record", "legacy"],
  ]),
  // The least recently touched records go first.
  [["file", state(Object.fromEntries(Array.from({ length: 1005 }, (_, index) => [`old-${index}`, { appliedBotDefault: "x", ...(index % 7 ? { touchedAt: (index * 37) % 1000 + 1 } : {}) }])))], ["updateRecord", "fresh", { appliedBotDefault: "y" }], ["setTrustDecision", "/synthetic/one", "yes"], ["inheritRecord", "old-900", "copy"], ["record", "old-0"], ["record", "old-900"]],
];

const revive = (patch: Record<string, unknown>) => Object.fromEntries(Object.entries(patch).map(([key, value]) => [key, (value as { $undefined?: boolean } | null)?.$undefined ? undefined : value]));
const timeless = (text: string) => text.replace(/("touchedAt": ?)1[0-9]{12}\b/g, '$1"T"');

const out: unknown[] = [];
for (const steps of sequences) {
  const root = mkdtempSync(path.join(os.tmpdir(), "pi-store-vectors-")), file = path.join(root, "pi", "state.json");
  const make = () => new PiSessionStore({ stateDir: root, childEnv: { PI_CODING_AGENT_DIR: path.join(root, "agent") }, homeDir: path.join(root, "account") });
  let store = make(), last: string | undefined;
  const results: unknown[] = [];
  for (const [name, ...args] of steps) {
    let answer: unknown;
    if (name === "reopen") store = make();
    else if (name === "file") { mkdirSync(path.dirname(file), { recursive: true }); writeFileSync(file, args[0] as string); chmodSync(file, 0o600); last = args[0] as string; }
    else if (name === "updateRecord") answer = await store.updateRecord(args[0] as string, revive(args[1] as Record<string, unknown>));
    else if (name === "updateRecordIf") answer = await store.updateRecordIf(args[0] as string, revive(args[1] as Record<string, unknown>), () => args[2] as boolean);
    else answer = await (store as unknown as Record<string, (...args: unknown[]) => Promise<unknown>>)[name]!(...args);
    const text = existsSync(file) ? readFileSync(file, "utf8") : undefined;
    // The file is noted when this step changed it.
    results.push({ ...(answer === undefined ? {} : { answer: JSON.parse(timeless(JSON.stringify(answer))) as unknown }), ...(text === undefined || text === last ? {} : { file: timeless(text) }) });
    last = text;
  }
  out.push({ steps, results });
  rmSync(root, { recursive: true, force: true });
}
const target = path.join(path.dirname(fileURLToPath(import.meta.url)), "pi-session-store.json");
writeFileSync(target, `${JSON.stringify(out)}\n`);
console.log(`${out.length} sequences, ${sequences.reduce((sum, steps) => sum + steps.length, 0)} steps`);
