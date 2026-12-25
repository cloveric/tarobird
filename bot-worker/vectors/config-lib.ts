// Shared by the generators for crates/config. Import this before anything of
// src: it takes the environment of the developer out of the recording.
import { mkdirSync, mkdtempSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";

for (const name of Object.keys(process.env)) if (!["PATH", "TMPDIR", "TMP", "TEMP"].includes(name)) delete process.env[name];
export const emptyHome = mkdtempSync(path.join(os.tmpdir(), "tb-config-vectors-"));
Object.assign(process.env, { HOME: emptyHome, USERPROFILE: emptyHome, CODEX_HOME: path.join(emptyHome, ".codex"), CCTB_TIMEZONE: "Pacific/Chatham", TAROBOT_MODEL_DISCOVERY: "0" });

process.on("exit", () => rmSync(emptyHome, { recursive: true, force: true }));
/** A PATH that offers Node and the system's own tools, but no engine of the developer's. */
export const closedPath = [path.join(emptyHome, "bin"), "/usr/bin", "/bin"].join(path.delimiter);
mkdirSync(path.join(emptyHome, "bin"));
symlinkSync(process.execPath, path.join(emptyHome, "bin", "node"));

/** The same "random" choices on every run. */
export function random(seed: number) {
  const next = () => {
    seed = (seed + 0x6d2b79f5) | 0;
    let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
  return {
    next,
    chance: (part: number) => next() < part,
    pick: <T>(items: readonly T[]): T => items[Math.floor(next() * items.length)]!,
    shuffle: <T>(items: readonly T[]): T[] => items.map(item => [next(), item] as const).sort((a, b) => a[0] - b[0]).map(([, item]) => item),
  };
}
export type Random = ReturnType<typeof random>;

/** What `console.error` got while `run` worked. */
export async function logged<T>(run: () => Promise<T> | T): Promise<{ value: T; log: string[] }> {
  const original = console.error, log: string[] = [];
  console.error = (...args: unknown[]) => { log.push(args.map(String).join(" ")); };
  try { return { value: await run(), log }; } finally { console.error = original; }
}

export async function outcome<T>(run: () => Promise<T> | T): Promise<{ ok: T } | { error: string }> {
  try { return { ok: await run() }; } catch (error) { return { error: `${(error as Error).constructor.name}: ${(error as Error).message}` }; }
}

export function save(name: string, data: Record<string, unknown[]>) {
  const lines = Object.entries(data).map(([key, cases]) => `${JSON.stringify(key)}: [\n${cases.map(entry => JSON.stringify(entry)).join(",\n")}\n]`);
  writeFileSync(path.join(import.meta.dirname, name), `{\n${lines.join(",\n")}\n}\n`);
  console.log(name, Object.entries(data).map(([key, cases]) => `${key} ${cases.length}`).join(", "));
}

const uuid = "0b0a7a3e-6f3b-4c55-9a53-0d6b1c1f2a3b";
export const ENGINES = ["codex", "claude", "antigravity", "kimi", "deepseek", "pi", "omp", "opencode", "custom-acp"] as const;
export const EFFORTS = ["off", "minimal", "low", "medium", "high", "xhigh", "max", "ultra", "persistent"] as const;
export const MODELS = [
  "gpt-6.3-astra", " GPT-6.3-Astra ", "gpt-6-luna", "gpt-5.5", "gpt-6.2-fixture-sol", "opus", "opus[1m]", "claude-haiku-4.5", "claude-opus-4-6[1M]", "claude-opus-4-5",
  "claude-sonnet-4-0", "kimi-k2.5", "gemini-3.7-flash-high", "provider/model", "deepseek-official/deepseek-v4-flash", "", "  ", "a b",
];
/** Values for each setting: good ones first, then wrong ones. */
export const FIELDS: Record<string, unknown[]> = {
  engine: [...ENGINES, "unknown", null, 3],
  customAgentId: ["agent-1", " a ", "", "x".repeat(48), "x".repeat(49), 1],
  role: ["dispatcher", "worker", null],
  approvalMode: ["normal", "full-auto", "bypass", "typo", null],
  claudePermissionMode: ["manual", "auto", "acceptEdits", "bad"],
  kimiAutoNeverAskAcknowledged: [true, false, "true"],
  codexRuntime: ["app-server", "process", "bad"],
  antigravityRuntime: ["print", "acp", ""],
  antigravityAcpLegacyTurnApproval: [true, false],
  locale: ["zh", "en", "ja-JP", " zh-CN ", "fr", "", "x".repeat(36), 5],
  verbosity: [0, 1, 2, 3, "1", 0.5],
  budgetUsd: [10, 0.25, 0, -1, "5", null],
  effort: [...EFFORTS, "extreme", null, ""],
  deepseekConfigSource: ["web", "desktop", "other"],
  model: [...MODELS, 7],
  claudeChrome: [true, false, "yes"],
  _clientChromeRevision: [uuid, "not-a-uuid"],
  codexServiceTier: ["fast", "priority", "ultrafast", "flex", "default", "standard"],
  claudeFastMode: [true, false, 1],
  ompServiceTier: ["default", "priority", "ultrafast", "flex", "fast"],
  _clientSpeedRevision: [uuid, ""],
  elementStream: [true, false, null],
  larkElementStream: [true, false, "x"],
  disableRuntimeTimeout: [true, false, 0],
  steerEnabled: [true, false, "off"],
  larkSteerEnabled: [true, false],
  steerWindowSeconds: [0, 30, 1.5, -1, 9007199254740992],
  larkSteerWindowSeconds: [12, "12"],
  timezone: ["Asia/Shanghai", "america/new_york", "+08:00", "Nowhere/City", "", 8],
  resume: [
    { sessionId: "s1", dirName: "d", workspacePath: "/tmp/w" }, { sessionId: "s1", dirName: "d", workspacePath: "/tmp/w", symlinkPath: "/tmp/l", extra: [1] },
    { sessionId: "s1" }, {}, null, "x", [],
  ],
  workspacePath: ["/tmp/current", " /tmp/padded ", "  ", "", 1],
  workspaceProfiles: [
    [], [{ name: "demo", path: "/tmp/demo", updatedAt: "2026-01-01T00:00:00.000Z" }, { name: "Alpha", path: "/tmp/a" }, { name: "demo", path: "/tmp/demo-new", updatedAt: " " }, { name: "", path: "/x" }, { name: "é", path: " " }, { name: "eb", path: "/y", updatedAt: " z " }, { name: "ea", path: " /z " }],
    [{ name: "demo" }], {}, null,
  ],
  groupMode: [
    { enabled: true, allowedChatIds: [-100123], listenAllChatIds: [] }, { enabled: false, allowedChatIds: [-100123, -100123, 42.5], listenAllChatIds: [1] },
    { allowedChatIds: [3, 2, 3], listenAllChatIds: [2, 2, 0.5], more: true }, {}, { enabled: "x" }, null, [],
  ],
  meeting: [{ enabled: true, transcriptKeep: 200 }, { transcriptKeep: 5 }, { respondIn: "im", pollIntervalMs: 1e9 }, {}, null],
  bus: [{ peers: "*", secret: "x" }, null, 1, []],
};
export const EXTRA: [string, unknown][] = [
  ["customFutureField", { keep: true, 7: "b", 3: "a", z: { 1: 1, a: 0 } }], ["2", "two"], ["10", 10], ["01", "not an index"], ["x-y", [1.0, 1e21, 1e-7, -0, 123456789012]],
  ["_note", "é \u007f \u2028 \"q\" \\ \n 😀"], ["", 0], ["nested", { list: [{ b: 1, a: null }, []], empty: {} }],
];

export function config(from: Random, options: { bad?: number; fields?: number } = {}): Record<string, unknown> {
  const { bad = 0.12, fields = 0.35 } = options;
  const entries: [string, unknown][] = [];
  for (const [key, values] of Object.entries(FIELDS)) {
    if (!from.chance(key === "engine" ? 0.9 : ["model", "effort", "approvalMode"].includes(key) ? 0.6 : fields)) continue;
    // The first values are the valid ones; how many differs, so ask for a third of the list at least.
    const good = Math.max(1, key === "engine" ? 9 : key === "effort" ? 9 : key === "model" ? values.length - 1 : Math.ceil(values.length / 2));
    entries.push([key, from.chance(bad) ? from.pick(values) : from.pick(values.slice(0, good))]);
  }
  for (const extra of EXTRA) if (from.chance(0.1)) entries.push(extra);
  return Object.fromEntries(from.shuffle(entries));
}
