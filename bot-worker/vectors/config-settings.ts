// Expected results from the original settings functions: each case is a few
// steps on one Bot's files, for crates/config/src/settings_vectors_tests.rs.
// Every engine is config-engine.mjs.
// Run: node_modules/.bin/tsx bot-worker/vectors/config-settings.ts
import { EFFORTS, ENGINES, FIELDS, config, emptyHome, outcome, random, save, type Random } from "./config-lib.js";
import { CODEX_CATALOGS, LEVELS, catalogPlan, engineEnv } from "./config-plans.js";
import { mkdirSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
import path from "node:path";

type Json = any;
const src = "../../src/runtime";
const { personaSettings } = await import(`${src}/persona-settings.js`), { permissionSettings } = await import(`${src}/permissions-settings.js`);
const { chromeSettings } = await import(`${src}/chrome-settings.js`), { workspaceSettings } = await import(`${src}/workspace-settings.js`);
const { effortSettings } = await import(`${src}/effort-settings.js`), { modelSettings } = await import(`${src}/model-settings.js`), { speedSettings } = await import(`${src}/speed-settings.js`);
const { permissionOptions } = await import("../../src/state/permission-options.js"), { ConfigFileSchema } = await import("../../src/state/config-file-schema.js");

const STALE = "a".repeat(64);
/** Longer than a persona may be; `$L` in the recording. */
const LONG = "p".repeat(40_000);
const from = random(77);
const out: Record<string, unknown[]> = {};
let turn = 0;

/** Random texts get numbers in the order they turn up in one case. */
function normalizer(root: string, exact: boolean) {
  const names = new Map<string, string>();
  const name = (kind: string) => (text: string) => {
    if (text === STALE) return text;
    if (!names.has(text)) names.set(text, `${kind}${names.size}`);
    return names.get(text)!;
  };
  return (value: Json): Json => {
    if (value === undefined) return null;
    let text = JSON.stringify(value).replaceAll(root, "$R").replaceAll(LONG, "$L");
    if (!exact) text = text.replace(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g, name("U")).replace(/(?<=")[0-9a-f]{64}(?=")/g, name("H"));
    return JSON.parse(text);
  };
}
/** The Bot's files with their texts. */
function files(root: string, below = ""): Record<string, string> {
  return Object.assign({}, ...readdirSync(path.join(root, below), { withFileTypes: true }).sort((a, b) => a.name < b.name ? -1 : 1).filter(entry => below || entry.name !== "home").map(entry => {
    const name = path.join(below, entry.name);
    return entry.isDirectory() ? files(root, name) : { [name]: readFileSync(path.join(root, name), "utf8") };
  }));
}

type Step = {
  patch?: Json; active?: number[]; cancel?: string; abortAt?: number; write?: string;
  refresh?: boolean; verified?: Json; prepared?: Json; selected?: string; bridge?: Json; conversation?: boolean;
};
/** What a step gives the settings function besides its patch. */
function tools(step: Step) {
  let calls = 0;
  const controller = new AbortController(), commits = [0, 0], used: Json[] = [];
  const active = () => {
    const count = step.active ?? [0], now = count[Math.min(calls++, count.length - 1)]!;
    if (step.abortAt === calls) controller.abort(new Error("gateway_call_timeout"));
    return now;
  };
  if (step.cancel === "aborted") controller.abort(new Error("gateway_call_timeout"));
  if (step.cancel === "reason") controller.abort("no error");
  const cancel = step.cancel === undefined && step.abortAt === undefined ? undefined : {
    signal: controller.signal, deadlineAt: Date.now() + (step.cancel === "expired" ? -1 : 600_000),
    onCommitStart: () => { commits[0]!++; if (step.cancel === "late") controller.abort(new Error("gateway_call_timeout")); return () => { commits[1]!++; }; },
  };
  const answers = (values: boolean[]) => { let asked = 0; return async () => { used.push("current"); return values[Math.min(asked++, values.length - 1)]!; }; };
  const verified = step.verified && { ...step.verified, current: answers(step.verified.current) };
  const prepared = step.prepared === undefined || step.prepared === "short" ? step.prepared && null : { ...step.prepared, current: answers(step.prepared.current) };
  const speak = (answer: Json) => { if (typeof answer === "string") throw new Error(answer); return structuredClone(answer); };
  const bridge = step.bridge && {
    ...("get" in step.bridge ? { getSpeedState: async () => speak(step.bridge.get) } : {}),
    ...("set" in step.bridge ? { setSpeedState: async (tier: string, given: Json, model?: string) => { used.push([tier, given !== undefined, model ?? null]); return speak(step.bridge.set); } } : {}),
  };
  return { active, cancel, verified, prepared, bridge, commits, used };
}

type Kind = "persona" | "permissions" | "chrome" | "workspace" | "effort" | "model" | "speed";
function run(kind: Kind, root: string, engine: Json, patch: Json, step: Step, tool: ReturnType<typeof tools>): Promise<Json> {
  switch (kind) {
    case "persona": return personaSettings(root, tool.active, patch);
    case "permissions": return permissionSettings(root, engine, tool.active, patch);
    case "chrome": return chromeSettings(root, engine, tool.active, patch);
    case "workspace": return workspaceSettings(root, tool.active, patch);
    case "effort": return effortSettings(root, engine, tool.active, patch, tool.cancel, tool.prepared);
    case "model": return modelSettings(root, engine, tool.active, patch, tool.verified ?? tool.cancel, step.refresh ?? false, tool.cancel, tool.prepared, step.selected);
    default: return speedSettings(root, engine, tool.active, { patch, cancel: tool.cancel, sessionBridge: tool.bridge, conversationScoped: step.conversation });
  }
}

/** One Bot: `next` gives the steps, knowing the settings shown last. */
async function bot(kind: Kind, engine: string, plan: Json, initial: Record<string, string>, count: number, next: (last: Json, index: number) => Step) {
  const root = path.join(emptyHome, `bot-${turn++}`), started = Date.now();
  mkdirSync(path.join(root, "home"), { recursive: true });
  for (const [name, text] of Object.entries(initial)) { mkdirSync(path.dirname(path.join(root, name)), { recursive: true }); writeFileSync(path.join(root, name), text.replaceAll("$R", root)); }
  writeFileSync(path.join(root, "home", "plan.json"), JSON.stringify(plan));
  const env = { ...engineEnv(root), FAKE_ENGINE: path.join(root, "home", "plan.json"), ...(plan.off ? { TAROBOT_MODEL_DISCOVERY: "0" } : {}) };
  for (const name of Object.keys(process.env)) delete process.env[name];
  Object.assign(process.env, env);
  const normal = normalizer(root, kind === "persona"), steps: Json[] = [], shown: string[] = [];
  let last: Json, exact: string | null = null, before = "";
  for (let index = 0; index < count; index++) {
    const step = next(last, index), tool = tools(step);
    if (step.write !== undefined) writeFileSync(path.join(root, "config.json"), step.write.replaceAll("$R", root));
    const revisions: Record<string, string | undefined> = { $last: shown.at(-1), $old: shown.at(-2) };
    const patch = step.patch?.revision in revisions ? { ...step.patch, revision: revisions[step.patch.revision] ?? STALE } : step.patch;
    const result = await outcome(() => run(kind, root, engine, patch && JSON.parse(JSON.stringify(patch).replaceAll("$R", root)), step, tool));
    if ("ok" in result && result.ok?.ok) { last = result.ok.settings; shown.push(last.revision); if (!index && !JSON.stringify(last).includes(root)) exact = last.revision; }
    const shows = normal(result), now = normal(files(root)), text = JSON.stringify(now);
    // `null`: the same files as after the step before.
    steps.push([step, shows, text === before ? null : now, tool.commits, normal(tool.used)]);
    before = text;
  }
  if (Date.now() - started > 2_000) console.log(kind, engine, Date.now() - started, JSON.stringify(plan).slice(0, 600));
  (out[kind] ??= []).push(JSON.parse(JSON.stringify([engine, plan, initial, exact, steps]).replaceAll(LONG, "$L")));
}

const some = <T>(items: readonly T[], most: number): T[] => from.shuffle(items).slice(0, Math.floor(from.next() * (most + 1)));
const revision = () => from.chance(0.8) ? "$last" : from.pick(["$old", STALE, "bad", ""]);
const broken = (engine: string) => from.pick(["{bad", "[]", "", JSON.stringify({ engine, effort: "extreme" }), JSON.stringify({ engine: "nothing" }), JSON.stringify({ engine: "kimi", model: "x" })]);
/** A Bot's configuration that is nearly always the one of `engine`. */
function saved(engine: string, set: Json = {}, fields = 0.2): string {
  if (from.chance(0.04)) return broken(engine);
  const value: Json = { ...set };
  // Most of what `config` makes has one setting that no longer reads: keep the others.
  for (const [key, setting] of Object.entries(config(from, { bad: 0, fields }))) if (!(key in value) && ConfigFileSchema.safeParse({ [key]: setting }).success) value[key] = setting;
  if (engine === "codex" && from.chance(0.3)) delete value.engine; else value.engine = from.chance(0.03) ? "kimi" : engine;
  if (value.role === "dispatcher") delete value.role;
  if (from.chance(0.5)) delete value.resume;
  return from.chance(0.7) ? `${JSON.stringify(value, null, 2)}\n` : JSON.stringify(value);
}
const step = (parts: Step, cancels = false): Step => ({
  ...parts, ...(from.chance(0.3) ? { active: from.pick([[1], [2, 0], [0, 0, 1], [0, 1]]) } : {}),
  ...(cancels && from.chance(0.18) ? from.pick([{ cancel: "aborted" }, { cancel: "reason" }, { cancel: "expired" }, { cancel: "late" }, { cancel: "live" }, { abortAt: 1 }, { abortAt: 2 }]) : {}),
});
const junk = () => from.pick([null, {}, "x", { revision: "$last" }, { revision: "$last", extra: 1 }]);

// ---- persona ------------------------------------------------------------
const START = "<!-- TaroBot persona: start -->", END = "<!-- TaroBot persona: end -->";
const DOCUMENTS = ["", "# Mine", "# Mine\n", "# Mine\n\n", `${START}\nold\n${END}`, `top\n${START}\n${END}\nbottom`, `top\r\n${START}\r\nwin\r\n${END}\r\nend`, `${START}\nopen`, `${END}\n${START}`, `${START}\na\n${END}${START}\nb\n${END}`, `${START}inline${END}`, `${START}\n${LONG}\n${END}`, "\ufeff# Bom\n", `${START}\nline 1\nline 2\n\n${END}\n`];
const TEXTS = ["", "Be kind.", "Two\nlines\n", "用中文回答。😀", `x${START}`, LONG, "$& $1 \\n", " padded ", "\r\n", "old"];
for (let index = 0; index < 90; index++) await bot("persona", "codex", {}, {
  ...(from.chance(0.75) ? { "workspace/AGENTS.md": from.pick(DOCUMENTS) } : {}), ...(from.chance(0.4) ? { "agent.md": from.pick(TEXTS) } : {}), ...(from.chance(0.2) ? { "agent.md.migrated": from.pick(TEXTS) } : {}),
}, 3, (_, at) => step(at && from.chance(0.9) ? { patch: from.chance(0.05) ? junk() : { revision: revision(), text: from.pick(TEXTS) } } : {}));

// ---- permissions --------------------------------------------------------
for (const engine of ENGINES) for (let index = 0; index < 26; index++) {
  const ids = [...permissionOptions(engine).map((option: Json) => option.id), "normal", "bypass", "claude-auto", "nonsense"];
  await bot("permissions", engine, {}, { "config.json": saved(engine, Object.fromEntries(["approvalMode", "claudePermissionMode", "codexRuntime", "antigravityRuntime", "antigravityAcpLegacyTurnApproval", "kimiAutoNeverAskAcknowledged"].filter(() => from.chance(0.5)).map(key => [key, FIELDS[key]![Math.floor(from.next() * 2)]]))) },
    4, (_, at) => step({ ...(at && from.chance(0.9) ? { patch: from.chance(0.04) ? junk() : { revision: revision(), choice: from.pick(ids) } } : {}), ...(from.chance(0.06) ? { write: saved(engine) } : {}) }));
}

// ---- Chrome and the workspace -------------------------------------------
for (let index = 0; index < 60; index++) {
  const engine = from.chance(0.85) ? "claude" : from.pick(ENGINES);
  await bot("chrome", engine, {}, { "config.json": saved(engine, from.chance(0.6) ? { claudeChrome: from.pick([true, false]) } : {}) }, 3, (_, at) => step(at ? { patch: from.chance(0.06) ? junk() : { revision: revision(), enabled: from.pick([true, false]) } } : {}));
}
for (let index = 0; index < 80; index++) await bot("workspace", "codex", {}, { "one/a.txt": "a", "two/b.txt": "b", ...(from.chance(0.04) ? {} : { "config.json": saved(from.pick(ENGINES), from.chance(0.7) ? { workspacePath: from.pick(["$R/one", " $R/two ", "", "/", "$R/one/../two"]) } : {}) }) },
  4, (_, at) => step(at ? { patch: from.chance(0.05) ? junk() : { revision: revision(), workspacePath: from.pick(["$R/one", "$R/two/", " $R/one ", "", "  ", "relative", "$R/none", "$R/one/a.txt", "$R/workspace", "$R/two/../one"]) } } : {}));

// ---- effort and model ---------------------------------------------------
const deepseekRows = [
  { id: "deepseek-official/deepseek-v4", provider: "deepseek-official", modelId: "deepseek-v4", label: "DeepSeek V4", efforts: ["", "high", "max"] }, { id: "openai/shared", provider: "openai", modelId: "shared", label: "Shared", efforts: [""] },
  { id: "other/shared", provider: "other", modelId: "shared", label: "Shared", efforts: ["", "low"] }, { id: "dsh-model:a%2Fb/c%20d", provider: "a/b", modelId: "c d", label: "C D", efforts: ["", "off"] },
];
const prepared = () => from.chance(0.12) ? from.pick([undefined, "short"]) : {
  catalog: from.chance(0.12) ? { choices: [{ id: "", efforts: [""] }], status: "unavailable", failureReason: "timeout" } : { choices: [{ id: "", label: "deepseek-official / DeepSeek V4", ...(from.chance(0.8) ? { provider: "deepseek-official", modelId: "deepseek-v4" } : {}), efforts: ["", "high", "max"] }, ...some(deepseekRows, 4)], status: from.pick(["ready", "ready", "no-models"]) },
  current: from.pick([[true], [true], [true], [false], [true, false]]),
};
const verified = () => ({ choices: [{ id: "", efforts: [""] }, ...some([{ id: "gpt-6.3-astra", label: "Astra", efforts: ["", "low", "high", "persistent"] }, { id: "gpt-6-luna", efforts: ["", "low"] }, { id: "vendor-max", efforts: ["", "max"] }], 3)], revision: from.pick(["r1", "r2", ""]), needsRefresh: from.chance(0.3), current: from.pick([[true], [true], [false], [true, false]]) });
const NAMES: Record<string, string[]> = {
  codex: ["gpt-6.3-astra", "gpt-6-luna", "gpt-5.5", "vendor-max", "GPT-6-LUNA"], claude: ["opus", "opus[1m]", "sonnet", "claude-nova-6", "claude-haiku-4.5", "Opus"], antigravity: ["gemini-4-argon-high", "gemini-4-argon", "gemini-pro-orchestrator"],
  kimi: ["kimi-code/k3", "k3.1", "kimi-k2.5"], deepseek: ["deepseek-official/deepseek-v4", "shared", "deepseek-v4", "a/b/c d", "dsh-model:a%2Fb/c%20d", "openai/shared"], pi: ["openai/gpt-6", "first/org/model:latest", "bad", "%ünï/x"], omp: ["openai/gpt-6", "second/m[1m]", "bad"], opencode: ["openai/gpt-6", "vendor/deep/model", "bad"], "custom-acp": ["anything"],
};
const KIMI = "default_model = \"kimi-code/k3\"\n[models.\"kimi-code/k3\"]\nprovider=\"p\"\nmodel=\"k3\"\ndisplay_name=\"K3\"\nsupport_efforts=[\"low\",\"high\"]\n[models.\"k3.1\"]\nprovider=\"p\"\nmodel=\"k3.1\"";
const setup = (engine: string): [Json, Record<string, string>] => [
  // DeepSeek's list is always one that was read before, or none.
  engine === "deepseek" || from.chance(0.12) ? { off: true } : from.chance(0.05) ? {} : engine === "kimi" || engine === "custom-acp" ? {} : catalogPlan(engine, from),
  { "config.json": saved(engine, { ...(from.chance(0.7) ? { model: from.pick(NAMES[engine]!) } : {}), ...(from.chance(0.6) ? { effort: from.pick(LEVELS) } : {}), ...(from.chance(0.5) ? { workspacePath: from.pick(["$R/work", "$R/none"]) } : {}) }, 0.1), "work/a.txt": "",
    ...(engine === "kimi" && from.chance(0.8) ? { "home/.kimi-code/config.toml": KIMI } : {}), ...(engine === "codex" && from.chance(0.3) ? from.pick(CODEX_CATALOGS) : {}) },
];
const levelFor = (last: Json, id?: string) => {
  const offered = id === undefined ? last?.choices : last?.choices.find((choice: Json) => choice.id === id)?.efforts;
  return from.chance(0.65) && offered?.length ? from.pick<string>(offered) : from.pick(["", ...EFFORTS, "extreme"]);
};
for (const engine of ENGINES) for (let index = 0; index < 13; index++) {
  const [plan, initial] = setup(engine), ready = engine === "deepseek" ? prepared() : undefined;
  await bot("effort", engine, plan, initial, 4, (last, at) => step({
    ...(at ? { patch: from.chance(0.04) ? junk() : { revision: revision(), effort: levelFor(last) } } : {}), ...(ready ? { prepared: ready } : {}), ...(from.chance(0.05) ? { write: setup(engine)[1]["config.json"] } : {}),
  }, true));
}
for (const engine of ENGINES) for (let index = 0; index < 20; index++) {
  const [plan, initial] = setup(engine), ready = engine === "deepseek" ? prepared() : undefined, picked = engine === "codex" && index % 2 ? verified() : undefined;
  await bot("model", engine, plan, initial, 4, (last, at) => {
    const model = from.chance(0.65) && last?.choices.length ? from.pick<Json>(last.choices).id : from.pick([...NAMES[engine]!, "", "default", "x".repeat(140), "a b"]);
    return step({
      ...(at ? { patch: from.chance(0.04) ? junk() : { revision: revision(), model, ...(from.chance(0.7) ? { effort: levelFor(last && { choices: last.choices }, model) } : {}) } } : {}),
      ...(ready ? { prepared: ready } : {}), ...(picked ? { verified: picked } : {}), ...(from.chance(0.2) ? { refresh: true } : {}), ...(engine === "opencode" && from.chance(0.3) ? { selected: from.pick(NAMES.opencode!) } : {}),
      ...(from.chance(0.05) ? { write: setup(engine)[1]["config.json"] } : {}),
    }, true);
  });
}

// ---- speed --------------------------------------------------------------
const TIERS = ["", "default", "priority", "ultrafast", "flex", "fast"];
const maybe = (key: string, values: unknown[], part = 0.4) => from.chance(part) ? { [key]: from.pick(values) } : {};
const observed = (engine: string, configured?: string): Json => from.chance(0.08) ? null : from.chance(0.04) ? "session failed" : {
  ...maybe("model", engine === "omp" ? NAMES.omp! : NAMES[engine]!, 0.6), ...(configured !== undefined && from.chance(0.6) ? { configured } : maybe("configured", TIERS)), ...maybe("effective", TIERS, 0.6), ...maybe("effectiveStatus", ["active", "off", "fallback", "unverified"], 0.6),
  ...maybe("reason", ["native words"]), ...maybe("reasonCode", ["worker_deferred", "session_fallback", "model_unsupported"]), live: from.chance(0.75),
  ...(engine === "claude" ? { ...maybe("fastModeState", ["on", "off"], 0.75), ...maybe("fastModeDisabledReason", ["free", "pending", "model_not_allowed", "sdk_opt_in_required", "org_rule", "COOLDOWN", "", "odd"]) } : {}),
  ...(engine === "omp" ? { ...maybe("serviceTiers", [["priority"], ["priority", "ultrafast"], []]), ...maybe("serviceTierCost", [{ priority: 2, flex: 0.5 }, { ultrafast: 6 }, {}]), ...maybe("fastModeSupported", [true, false]), ...maybe("fastModeEnabled", [true, false]), ...maybe("fastModeActive", [true, false]), ...maybe("slowModeSupported", [true, false]), ...maybe("supportsUltrafastCommand", [true, false]) } : {}),
};
for (const engine of ["codex", "claude", "omp", "codex", "claude", "omp", "codex", "claude", "omp", "pi"]) for (let index = 0; index < 22; index++) {
  const [plan, initial] = setup(engine), key = engine === "codex" ? "codexServiceTier" : engine === "claude" ? "claudeFastMode" : "ompServiceTier";
  if (engine === "codex" && from.chance(0.4)) initial["home/.codex/config.toml"] = `model = "${from.pick(NAMES.codex!)}"\nservice_tier = "${from.pick(["fast", "flex", "default", "odd"])}"\n`;
  if (from.chance(0.6)) try { initial["config.json"] = JSON.stringify({ ...JSON.parse(initial["config.json"]!), [key]: from.pick(FIELDS[key]!.slice(0, engine === "claude" ? 2 : 5)) }); } catch { /* a broken file stays as it is */ }
  const conversation = engine === "omp" && from.chance(0.4), linked = from.chance(0.65), steady = from.chance(0.7) ? observed(engine) : undefined;
  await bot("speed", engine, plan, initial, 4, (last, at) => step({
    ...(at ? { patch: from.chance(0.04) ? junk() : { revision: revision(), tier: from.chance(0.7) && last?.tiers.length ? from.pick<Json>(last.tiers).id : from.pick([...TIERS, "turbo"]), ...(from.chance(0.1) ? { conversationId: "c1" } : {}) } } : {}),
    ...(linked ? { bridge: { ...(from.chance(0.95) ? { get: steady === undefined ? observed(engine, last?.configured) : steady } : {}), ...(from.chance(0.9) ? { set: from.pick([{ ok: true, state: { ...observed("omp"), live: true } }, { ok: true, state: { live: true, configured: "priority", effective: "priority", effectiveStatus: "active" } }, { ok: false, error: "speed_session_busy" }, { ok: false, error: "speed_apply_failed", detail: "why" }, "speed_apply_failed", "native words"]) } : {}) } } : {}),
    ...(conversation ? { conversation } : {}), ...(from.chance(0.05) ? { write: setup(engine)[1]["config.json"] } : {}),
  }, true));
}
save("config-settings.json", out);
